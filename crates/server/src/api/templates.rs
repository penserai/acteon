//! Template and profile API endpoints.
//!
//! CRUD operations for payload templates, template profiles, and preview rendering.

use crate::auth::context::{ScopedJson, ScopedQuery};
use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use acteon_core::template::{
    Template, TemplateProfile, TemplateProfileField, validate_template_content,
    validate_template_name,
};
use acteon_state::KeyKind;

use super::AppState;
use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

/// Request body for creating a template.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTemplateRequest {
    /// Template name (unique within namespace + tenant).
    #[schema(example = "welcome-email")]
    pub name: String,
    /// Namespace this template belongs to.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant this template belongs to.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
    /// Raw `MiniJinja` template content.
    pub content: String,
    /// Optional description.
    #[serde(default)]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

/// Request body for updating a template.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateTemplateRequest {
    /// Updated template content.
    #[serde(default)]
    pub content: Option<String>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated labels.
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

/// Template response.
#[derive(Debug, Serialize, ToSchema)]
pub struct TemplateResponse {
    /// Unique template ID.
    pub id: String,
    /// Template name.
    pub name: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Raw template content.
    pub content: String,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// When the template was created.
    pub created_at: DateTime<Utc>,
    /// When the template was last updated.
    pub updated_at: DateTime<Utc>,
    /// Arbitrary labels.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

/// Response for listing templates.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListTemplatesResponse {
    /// List of templates.
    pub templates: Vec<TemplateResponse>,
    /// Number of results in this page.
    pub count: usize,
    /// Continue even when this page is empty.
    pub next_cursor: Option<String>,
    /// Catalog entries examined within this request's bounded budget.
    pub examined: usize,
    /// Whether discovery is advancing legacy index migration.
    pub index_migration: bool,
}

/// Request body for creating a template profile.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProfileRequest {
    /// Profile name (unique within namespace + tenant).
    #[schema(example = "welcome-profile")]
    pub name: String,
    /// Namespace this profile belongs to.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant this profile belongs to.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
    /// Field-to-template mappings.
    pub fields: HashMap<String, TemplateProfileField>,
    /// Optional description.
    #[serde(default)]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

/// Request body for updating a template profile.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProfileRequest {
    /// Updated field mappings.
    #[serde(default)]
    pub fields: Option<HashMap<String, TemplateProfileField>>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated labels.
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

/// Template profile response.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileResponse {
    /// Unique profile ID.
    pub id: String,
    /// Profile name.
    pub name: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Field-to-template mappings.
    pub fields: HashMap<String, TemplateProfileField>,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// When the profile was created.
    pub created_at: DateTime<Utc>,
    /// When the profile was last updated.
    pub updated_at: DateTime<Utc>,
    /// Arbitrary labels.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

/// Response for listing template profiles.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListProfilesResponse {
    /// List of profiles.
    pub profiles: Vec<ProfileResponse>,
    /// Number of results in this page.
    pub count: usize,
    /// Continue even when this page is empty.
    pub next_cursor: Option<String>,
    /// Catalog entries examined within this request's bounded budget.
    pub examined: usize,
    /// Whether discovery is advancing legacy index migration.
    pub index_migration: bool,
}

/// Request body for template render preview.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RenderPreviewRequest {
    /// Profile name to render.
    pub profile: String,
    /// Namespace of the profile.
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant of the profile.
    #[schema(ignore)]
    pub tenant: String,
    /// Test payload variables.
    pub payload: serde_json::Value,
    /// Optional test attachments whose metadata will be available in templates
    /// as `attachments` (list) and `attachments_by_id` (map).
    #[serde(default)]
    pub attachments: Vec<acteon_core::Attachment>,
}

/// Template render preview response.
#[derive(Debug, Serialize, ToSchema)]
pub struct RenderPreviewResponse {
    /// Rendered field values.
    pub rendered: HashMap<String, String>,
}

/// Query parameters for listing templates and profiles.
#[derive(Debug, Deserialize, IntoParams)]
pub struct ListTemplatesParams {
    /// Filter by namespace (optional).
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    /// Filter by tenant (optional).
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

fn default_limit() -> usize {
    100
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn load_template(
    store: &dyn acteon_state::StateStore,
    id: &str,
) -> Result<Option<Template>, String> {
    acteon_state::templates::load::<Template>(store, id)
        .await
        .map(|observed| observed.map(|record| record.value().clone()))
        .map_err(|error| error.to_string())
}

async fn load_profile(
    store: &dyn acteon_state::StateStore,
    id: &str,
) -> Result<Option<TemplateProfile>, String> {
    acteon_state::templates::load::<TemplateProfile>(store, id)
        .await
        .map(|observed| observed.map(|record| record.value().clone()))
        .map_err(|error| error.to_string())
}

fn template_to_response(t: &Template) -> TemplateResponse {
    TemplateResponse {
        id: t.id.clone(),
        name: t.name.clone(),
        namespace: t.namespace.clone(),
        tenant: t.tenant.clone(),
        content: t.content.clone(),
        description: t.description.clone(),
        created_at: t.created_at,
        updated_at: t.updated_at,
        labels: t.labels.clone(),
    }
}

fn profile_to_response(p: &TemplateProfile) -> ProfileResponse {
    ProfileResponse {
        id: p.id.clone(),
        name: p.name.clone(),
        namespace: p.namespace.clone(),
        tenant: p.tenant.clone(),
        fields: p.fields.clone(),
        description: p.description.clone(),
        created_at: p.created_at,
        updated_at: p.updated_at,
        labels: p.labels.clone(),
    }
}

fn error_response(status: StatusCode, message: &str) -> axum::response::Response {
    (
        status,
        Json(serde_json::json!(ErrorResponse {
            error: message.to_owned(),
        })),
    )
        .into_response()
}

/// Validate template content compiles as valid `MiniJinja`.
///
/// Compile without rendering: validation must not evaluate expressions or loops,
/// and unknown variables at this stage do not conceal actual syntax errors.
pub(crate) fn validate_template_syntax(content: &str) -> Result<(), String> {
    let mut env = minijinja::Environment::new();
    env.set_recursion_limit(64);
    env.template_from_str(content)
        .map(|_| ())
        .map_err(|error| format!("template syntax error: {error}"))
}

pub(crate) fn validate_profile_fields(
    fields: &HashMap<String, TemplateProfileField>,
) -> Result<(), String> {
    acteon_core::template::validate_profile_field_count(fields.len())?;
    for field in fields.values() {
        match field {
            TemplateProfileField::Inline(content) => {
                validate_template_content(content)?;
                validate_template_syntax(content)?;
            }
            TemplateProfileField::Ref { template_ref } => validate_template_name(template_ref)?,
        }
    }
    Ok(())
}

fn replace_api_labels(
    current: &mut HashMap<String, String>,
    replacement: &HashMap<String, String>,
) -> Result<(), String> {
    let source = current.get("_source").cloned();
    if replacement
        .get("_source")
        .is_some_and(|value| Some(value) != source.as_ref())
    {
        return Err("the _source label is read-only".into());
    }
    current.clone_from(replacement);
    if let Some(source) = source {
        current.insert("_source".into(), source);
    }
    Ok(())
}

fn catalog_error(error: acteon_state::templates::CatalogError) -> axum::response::Response {
    use acteon_state::templates::CatalogError;
    let (status, message) = match error {
        CatalogError::Conflict(message) => (StatusCode::CONFLICT, message),
        CatalogError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        CatalogError::Store(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    error_response(status, &message)
}

pub(crate) async fn refresh_catalog(gateway: &acteon_gateway::Gateway) {
    // Read a complete revision after persistence, never replay a delayed local
    // patch over a newer edit. Background sync retries a failed refresh.
    if let Err(error) = gateway.sync_templates_from_store().await {
        tracing::warn!(%error, "template catalog committed; local refresh will retry");
    }
}

// ---------------------------------------------------------------------------
// Authorization helpers
// ---------------------------------------------------------------------------

/// `403 Forbidden` for a caller whose grants don't cover `(namespace, tenant)`.
fn tenant_forbidden(namespace: &str, tenant: &str) -> axum::response::Response {
    error_response(
        StatusCode::FORBIDDEN,
        &format!("forbidden: no grant covers tenant={tenant} namespace={namespace}"),
    )
}

/// `403 Forbidden` for a caller whose role lacks template-management rights.
fn manage_forbidden() -> axum::response::Response {
    error_response(
        StatusCode::FORBIDDEN,
        "insufficient permissions: templates manage requires admin or operator role",
    )
}

// ---------------------------------------------------------------------------
// Template handlers
// ---------------------------------------------------------------------------

/// `POST /v1/templates` -- create a template.
#[utoipa::path(
    post,
    path = "/v1/templates",
    tag = "Templates",
    summary = "Create a template",
    description = "Creates a new payload template. Validates name, content size, and `MiniJinja` syntax.",
    request_body(content = CreateTemplateRequest, description = "Template definition"),
    responses(
        (status = 201, description = "Template created", body = TemplateResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 409, description = "A template with this name already exists in the scope", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn create_template(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateTemplateRequest>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::TemplatesManage) {
        return manage_forbidden();
    }
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    if let Err(error) = validate_template_name(&req.name) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    if req.labels.contains_key("_source") {
        return error_response(
            StatusCode::BAD_REQUEST,
            "the _source label is reserved for static configuration",
        );
    }
    if let Err(error) = validate_template_content(&req.content)
        .and_then(|()| validate_template_syntax(&req.content))
    {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    let now = Utc::now();
    let record = Template {
        id: uuid::Uuid::new_v4().to_string(),
        name: req.name,
        namespace: req.namespace,
        tenant: req.tenant,
        content: req.content,
        description: req.description,
        labels: req.labels,
        created_at: now,
        updated_at: now,
    };
    let gw = state.gateway.as_ref();
    if let Err(error) = acteon_state::templates::create(gw.state_store().as_ref(), &record).await {
        return catalog_error(error);
    }
    refresh_catalog(gw).await;
    (
        StatusCode::CREATED,
        Json(serde_json::json!(template_to_response(&record))),
    )
        .into_response()
}

/// `GET /v1/templates` -- list templates.
#[utoipa::path(
    get,
    path = "/v1/templates",
    tag = "Templates",
    summary = "List templates",
    description = "Returns one bounded page in the authenticated scope. Follow next_cursor even on empty pages, preserving limit and offset.",
    params(ListTemplatesParams),
    responses(
        (status = 200, description = "Template list", body = ListTemplatesResponse),
        (status = 400, description = "Invalid pagination query", body = ErrorResponse),
        (status = 403, description = "Scope access denied", body = ErrorResponse),
        (status = 503, description = "Discovery unavailable", body = ErrorResponse),
    )
)]
pub async fn list_templates(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListTemplatesParams>,
) -> impl IntoResponse {
    let page = match super::catalog_page::page::<Template>(
        state.gateway.state_store().as_ref(),
        &identity,
        super::catalog_page::CatalogQuery {
            kind: KeyKind::Template,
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
    let templates: Vec<_> = page.entries.iter().map(template_to_response).collect();
    Json(ListTemplatesResponse {
        count: templates.len(),
        templates,
        next_cursor: page.next_cursor,
        examined: page.examined,
        index_migration: page.index_migration,
    })
    .into_response()
}

/// `GET /v1/templates/{id}` -- get a single template.
#[utoipa::path(
    get,
    path = "/v1/templates/{id}",
    tag = "Templates",
    summary = "Get template details",
    description = "Returns the full details of a template.",
    params(("id" = String, Path, description = "Template ID")),
    responses(
        (status = 200, description = "Template details", body = TemplateResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn get_template(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    match load_template(state_store.as_ref(), &id).await {
        Ok(Some(tpl)) => {
            if !identity.can_manage_scope(&tpl.tenant, &tpl.namespace) {
                return tenant_forbidden(&tpl.namespace, &tpl.tenant);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!(template_to_response(&tpl))),
            )
                .into_response()
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("template not found: {id}")),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// `PUT /v1/templates/{id}` -- update a template.
#[utoipa::path(
    put,
    path = "/v1/templates/{id}",
    tag = "Templates",
    summary = "Update a template",
    description = "Updates fields of an existing template.",
    params(("id" = String, Path, description = "Template ID")),
    request_body(content = UpdateTemplateRequest, description = "Fields to update"),
    responses(
        (status = 200, description = "Updated template", body = TemplateResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Concurrent catalog mutation", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn update_template(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(req): Json<UpdateTemplateRequest>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::TemplatesManage) {
        return manage_forbidden();
    }
    let gw = state.gateway.as_ref();
    let store = gw.state_store().as_ref();
    for _ in 0..8 {
        let observed = match acteon_state::templates::load::<Template>(store, &id).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "template not found"),
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        let mut record = observed.value().clone();
        if !identity.can_manage_scope(&record.tenant, &record.namespace) {
            return tenant_forbidden(&record.namespace, &record.tenant);
        }
        if let Some(content) = &req.content {
            if let Err(error) =
                validate_template_content(content).and_then(|()| validate_template_syntax(content))
            {
                return error_response(StatusCode::BAD_REQUEST, &error);
            }
            record.content.clone_from(content);
        }
        if let Some(description) = &req.description {
            record.description = Some(description.clone());
        }
        if let Some(labels) = &req.labels
            && let Err(error) = replace_api_labels(&mut record.labels, labels)
        {
            return error_response(StatusCode::BAD_REQUEST, &error);
        }
        record.updated_at = Utc::now();
        match acteon_state::templates::replace_observed(store, &observed, &record).await {
            Ok(false) => {}
            Err(error) => return catalog_error(error),
            Ok(true) => {
                refresh_catalog(gw).await;
                return (
                    StatusCode::OK,
                    Json(serde_json::json!(template_to_response(&record))),
                )
                    .into_response();
            }
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "template catalog changed repeatedly; retry the request",
    )
}

/// `DELETE /v1/templates/{id}` -- delete a template.
#[utoipa::path(
    delete,
    path = "/v1/templates/{id}",
    tag = "Templates",
    summary = "Delete a template",
    description = "Removes a template. Returns 409 if profiles reference it.",
    params(("id" = String, Path, description = "Template ID")),
    responses(
        (status = 204, description = "Template deleted"),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Template is referenced by profiles", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn delete_template(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::TemplatesManage) {
        return manage_forbidden();
    }
    let gw = state.gateway.as_ref();
    let store = gw.state_store().as_ref();
    for _ in 0..8 {
        let observed = match acteon_state::templates::load::<Template>(store, &id).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "template not found"),
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        let record = observed.value();
        if !identity.can_manage_scope(&record.tenant, &record.namespace) {
            return tenant_forbidden(&record.namespace, &record.tenant);
        }
        match acteon_state::templates::delete_observed(store, &observed).await {
            Ok(false) => {}
            Err(error) => return catalog_error(error),
            Ok(true) => {
                refresh_catalog(gw).await;
                return StatusCode::NO_CONTENT.into_response();
            }
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "template catalog changed repeatedly; retry the request",
    )
}

// ---------------------------------------------------------------------------
// Profile handlers
// ---------------------------------------------------------------------------

/// `POST /v1/templates/profiles` -- create a template profile.
#[utoipa::path(
    post,
    path = "/v1/templates/profiles",
    tag = "Templates",
    summary = "Create a template profile",
    description = "Creates a new template profile with field-to-template mappings.",
    request_body(content = CreateProfileRequest, description = "Profile definition"),
    responses(
        (status = 201, description = "Profile created", body = ProfileResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 409, description = "A profile with this name already exists in the scope", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn create_profile(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateProfileRequest>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::TemplatesManage) {
        return manage_forbidden();
    }
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    if let Err(error) = validate_template_name(&req.name) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    if req.labels.contains_key("_source") {
        return error_response(
            StatusCode::BAD_REQUEST,
            "the _source label is reserved for static configuration",
        );
    }
    if let Err(error) = validate_profile_fields(&req.fields) {
        return error_response(StatusCode::BAD_REQUEST, &error);
    }
    let now = Utc::now();
    let record = TemplateProfile {
        id: uuid::Uuid::new_v4().to_string(),
        name: req.name,
        namespace: req.namespace,
        tenant: req.tenant,
        fields: req.fields,
        description: req.description,
        labels: req.labels,
        created_at: now,
        updated_at: now,
    };
    let gw = state.gateway.as_ref();
    if let Err(error) = acteon_state::templates::create(gw.state_store().as_ref(), &record).await {
        return catalog_error(error);
    }
    refresh_catalog(gw).await;
    (
        StatusCode::CREATED,
        Json(serde_json::json!(profile_to_response(&record))),
    )
        .into_response()
}

/// `GET /v1/templates/profiles` -- list template profiles.
#[utoipa::path(
    get,
    path = "/v1/templates/profiles",
    tag = "Templates",
    summary = "List template profiles",
    description = "Returns one bounded page in the authenticated scope. Follow next_cursor even on empty pages, preserving limit and offset.",
    params(ListTemplatesParams),
    responses(
        (status = 200, description = "Profile list", body = ListProfilesResponse),
        (status = 400, description = "Invalid pagination query", body = ErrorResponse),
        (status = 403, description = "Scope access denied", body = ErrorResponse),
        (status = 503, description = "Discovery unavailable", body = ErrorResponse),
    )
)]
pub async fn list_profiles(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListTemplatesParams>,
) -> impl IntoResponse {
    let page = match super::catalog_page::page::<TemplateProfile>(
        state.gateway.state_store().as_ref(),
        &identity,
        super::catalog_page::CatalogQuery {
            kind: KeyKind::TemplateProfile,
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
    let profiles: Vec<_> = page.entries.iter().map(profile_to_response).collect();
    Json(ListProfilesResponse {
        count: profiles.len(),
        profiles,
        next_cursor: page.next_cursor,
        examined: page.examined,
        index_migration: page.index_migration,
    })
    .into_response()
}

/// `GET /v1/templates/profiles/{id}` -- get a single profile.
#[utoipa::path(
    get,
    path = "/v1/templates/profiles/{id}",
    tag = "Templates",
    summary = "Get template profile details",
    description = "Returns the full details of a template profile.",
    params(("id" = String, Path, description = "Profile ID")),
    responses(
        (status = 200, description = "Profile details", body = ProfileResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn get_profile(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    match load_profile(state_store.as_ref(), &id).await {
        Ok(Some(prof)) => {
            if !identity.can_manage_scope(&prof.tenant, &prof.namespace) {
                return tenant_forbidden(&prof.namespace, &prof.tenant);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!(profile_to_response(&prof))),
            )
                .into_response()
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("profile not found: {id}")),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// `PUT /v1/templates/profiles/{id}` -- update a template profile.
#[utoipa::path(
    put,
    path = "/v1/templates/profiles/{id}",
    tag = "Templates",
    summary = "Update a template profile",
    description = "Updates fields of an existing template profile.",
    params(("id" = String, Path, description = "Profile ID")),
    request_body(content = UpdateProfileRequest, description = "Fields to update"),
    responses(
        (status = 200, description = "Updated profile", body = ProfileResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Concurrent catalog mutation", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn update_profile(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(req): Json<UpdateProfileRequest>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::TemplatesManage) {
        return manage_forbidden();
    }
    let gw = state.gateway.as_ref();
    let store = gw.state_store().as_ref();
    for _ in 0..8 {
        let observed = match acteon_state::templates::load::<TemplateProfile>(store, &id).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "profile not found"),
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        let mut record = observed.value().clone();
        if !identity.can_manage_scope(&record.tenant, &record.namespace) {
            return tenant_forbidden(&record.namespace, &record.tenant);
        }
        if let Some(fields) = &req.fields {
            if let Err(error) = validate_profile_fields(fields) {
                return error_response(StatusCode::BAD_REQUEST, &error);
            }
            record.fields.clone_from(fields);
        }
        if let Some(description) = &req.description {
            record.description = Some(description.clone());
        }
        if let Some(labels) = &req.labels
            && let Err(error) = replace_api_labels(&mut record.labels, labels)
        {
            return error_response(StatusCode::BAD_REQUEST, &error);
        }
        record.updated_at = Utc::now();
        match acteon_state::templates::replace_observed(store, &observed, &record).await {
            Ok(false) => {}
            Err(error) => return catalog_error(error),
            Ok(true) => {
                refresh_catalog(gw).await;
                return (
                    StatusCode::OK,
                    Json(serde_json::json!(profile_to_response(&record))),
                )
                    .into_response();
            }
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "template catalog changed repeatedly; retry the request",
    )
}

/// `DELETE /v1/templates/profiles/{id}` -- delete a template profile.
#[utoipa::path(
    delete,
    path = "/v1/templates/profiles/{id}",
    tag = "Templates",
    summary = "Delete a template profile",
    description = "Removes a template profile.",
    params(("id" = String, Path, description = "Profile ID")),
    responses(
        (status = 204, description = "Profile deleted"),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Concurrent catalog mutation", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn delete_profile(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::TemplatesManage) {
        return manage_forbidden();
    }
    let gw = state.gateway.as_ref();
    let store = gw.state_store().as_ref();
    for _ in 0..8 {
        let observed = match acteon_state::templates::load::<TemplateProfile>(store, &id).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "profile not found"),
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        let record = observed.value();
        if !identity.can_manage_scope(&record.tenant, &record.namespace) {
            return tenant_forbidden(&record.namespace, &record.tenant);
        }
        match acteon_state::templates::delete_observed(store, &observed).await {
            Ok(false) => {}
            Err(error) => return catalog_error(error),
            Ok(true) => {
                refresh_catalog(gw).await;
                return StatusCode::NO_CONTENT.into_response();
            }
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "template catalog changed repeatedly; retry the request",
    )
}

// ---------------------------------------------------------------------------
// Render preview handler
// ---------------------------------------------------------------------------

/// `POST /v1/templates/render` -- preview template rendering.
#[utoipa::path(
    post,
    path = "/v1/templates/render",
    tag = "Templates",
    summary = "Preview template rendering",
    description = "Renders a template profile against a test payload without dispatching.",
    request_body(content = RenderPreviewRequest, description = "Profile name and test payload"),
    responses(
        (status = 200, description = "Rendered output", body = RenderPreviewResponse),
        (status = 400, description = "Render error", body = ErrorResponse),
        (status = 404, description = "Profile not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn render_preview(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<RenderPreviewRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }

    let gw = state.gateway.as_ref();

    let Some((profile, scoped_templates)) =
        gw.template_render_snapshot(&req.namespace, &req.tenant, &req.profile)
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("profile not found: {}", req.profile),
        );
    };

    match acteon_gateway::template_engine::render_profile(
        &profile,
        &scoped_templates,
        &req.payload,
        &req.attachments,
    ) {
        Ok(result) => (
            StatusCode::OK,
            Json(serde_json::json!(RenderPreviewResponse {
                rendered: result.fields,
            })),
        )
            .into_response(),
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// `POST /v1/templates/reload` -- re-read the static templates TOML
/// manifest and reconcile its entries against the running gateway +
/// state store. Touches only records carrying `_source = "toml"`.
#[utoipa::path(
    post,
    path = "/v1/templates/reload",
    tag = "Templates",
    summary = "Reload static templates",
    description = "Re-reads the configured templates manifest and reconciles its entries. Returns counts of upserted/deleted templates and profiles plus any skipped entries.",
    responses(
        (status = 200, description = "Reload complete", body = serde_json::Value),
        (status = 400, description = "No manifest_file configured", body = ErrorResponse),
        (status = 500, description = "Reload failed", body = ErrorResponse),
    )
)]
pub async fn reload_static_templates(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
) -> impl IntoResponse {
    if identity.role != crate::auth::role::Role::Admin {
        return error_response(
            StatusCode::FORBIDDEN,
            "reloading static templates requires admin role",
        );
    }
    let Some(handle) = state.static_templates.clone() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "no static templates manifest configured ([server.templates].manifest_file is unset)",
        );
    };
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store().clone();

    match crate::templates_loader::reload_from_file(&handle.path, &state.gateway, &state_store)
        .await
    {
        Ok(report) => {
            handle.nudge.notify_waiters();
            (StatusCode::OK, Json(serde_json::json!(report))).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

crate::auth::context::scoped_body!(
    CreateProfileRequest,
    CreateTemplateRequest,
    RenderPreviewRequest
);
