use acteon_ops::acteon_client::{ListSilencesQuery, RecurringFilter, VerifyHashChainRequest};
use rmcp::{
    ErrorData as McpError,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock as Content},
    tool, tool_router,
};

use crate::server::ActeonMcpServer;

use super::helpers::{
    build_create_profile, build_create_quota, build_create_recurring, build_create_retention,
    build_create_silence, build_create_template, build_render_preview, build_update_profile,
    build_update_quota, build_update_recurring, build_update_retention, build_update_silence,
    build_update_template, mcp_err,
};
use super::params::{
    ComplianceStatusParams, ListApprovalsParams, ManageCircuitBreakerParams, ManageDlqParams,
    ManageGroupsParams, ManagePluginsParams, ManageQuotasParams, ManageRecurringParams,
    ManageRetentionParams, ManageSilencesParams, ManageTemplateProfilesParams,
    ManageTemplatesParams, ProviderHealthParams,
};

#[tool_router(router = management_tool_router, vis = "pub(super)")]
impl ActeonMcpServer {
    /// Manage a circuit breaker (trip or reset).
    #[tool(
        description = "Trip (force open) or reset (force close) a circuit breaker for a provider."
    )]
    async fn manage_circuit_breaker(
        &self,
        Parameters(p): Parameters<ManageCircuitBreakerParams>,
    ) -> Result<CallToolResult, McpError> {
        let result = match p.action.as_str() {
            "trip" => self.ops.trip_circuit_breaker(p.provider).await,
            "reset" => self.ops.reset_circuit_breaker(p.provider).await,
            _ => {
                return Ok(CallToolResult::error(vec![Content::text(
                    "Invalid action: must be 'trip' or 'reset'",
                )]));
            }
        };

        match result {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Manage recurring actions (CRUD + pause/resume).
    #[tool(
        description = "Manage recurring actions. Actions: list, get, create, update, delete, pause, resume. id for get/delete/pause/resume; data JSON for create/update."
    )]
    async fn manage_recurring(
        &self,
        Parameters(p): Parameters<ManageRecurringParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => {
                let filter = RecurringFilter {
                    status: p.status,
                    limit: p.limit,
                    offset: p.offset,
                    cursor: p.cursor,
                };
                match self.ops.list_recurring(&filter).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "get" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for get"))?;
                match self.ops.get_recurring(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req = build_create_recurring(&data)?;
                match self.ops.create_recurring(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "update" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for update"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let update = build_update_recurring(&data);
                match self.ops.update_recurring(id, &update).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for delete"))?;
                match self.ops.delete_recurring(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Recurring action '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "pause" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for pause"))?;
                match self.ops.pause_recurring(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "resume" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for resume"))?;
                match self.ops.resume_recurring(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete, pause, resume"
            ))])),
        }
    }

    /// Manage quota policies (CRUD + usage).
    #[tool(
        description = "Manage quota policies. Actions: list, get, create, update, delete, usage. id for get/update/delete/usage; data JSON for create/update. For list, follow next_cursor even on empty pages, preserving provider, principal, limit and offset."
    )]
    async fn manage_quotas(
        &self,
        Parameters(p): Parameters<ManageQuotasParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => {
                match self
                    .ops
                    .list_quotas_page(&acteon_ops::acteon_client::QuotaQuery {
                        provider: p.provider,
                        principal: p.principal,
                        limit: p.limit,
                        offset: p.offset,
                        cursor: p.cursor,
                    })
                    .await
                {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "get" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for get"))?;
                match self.ops.get_quota(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req = build_create_quota(&data)?;
                match self.ops.create_quota(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "update" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for update"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let update = build_update_quota(&data);
                match self.ops.update_quota(id, &update).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for delete"))?;
                match self.ops.delete_quota(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Quota '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "usage" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for usage"))?;
                match self.ops.get_quota_usage(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete, usage"
            ))])),
        }
    }

    /// Manage data retention policies (CRUD).
    #[tool(
        description = "Manage data retention policies. Actions: list, get, create, update, delete. id for get/update/delete; data JSON for create/update. For list, follow next_cursor even on empty pages, keeping limit and offset unchanged."
    )]
    async fn manage_retention(
        &self,
        Parameters(p): Parameters<ManageRetentionParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => match self
                .ops
                .list_retention_page(&acteon_ops::acteon_client::RetentionQuery {
                    limit: p.limit,
                    offset: p.offset,
                    cursor: p.cursor,
                })
                .await
            {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "get" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for get"))?;
                match self.ops.get_retention(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req = build_create_retention(&data);
                match self.ops.create_retention(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "update" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for update"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let update = build_update_retention(&data);
                match self.ops.update_retention(id, &update).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for delete"))?;
                match self.ops.delete_retention(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Retention policy '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete"
            ))])),
        }
    }

    /// Manage payload templates (CRUD).
    #[tool(
        description = "Manage payload templates. List accepts limit/offset/cursor: follow next_cursor even on empty pages, preserving limit/offset. Actions: list, get, create, update, delete. id for get/update/delete; data JSON for create/update."
    )]
    async fn manage_templates(
        &self,
        Parameters(p): Parameters<ManageTemplatesParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => match self
                .ops
                .list_templates_page(&acteon_ops::acteon_client::TemplateQuery {
                    limit: p.limit,
                    offset: p.offset,
                    cursor: p.cursor,
                })
                .await
            {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "get" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for get"))?;
                match self.ops.get_template(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req = build_create_template(&data)?;
                match self.ops.create_template(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "update" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for update"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let update = build_update_template(&data);
                match self.ops.update_template(id, &update).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for delete"))?;
                match self.ops.delete_template(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Template '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete"
            ))])),
        }
    }

    /// Manage template profiles (CRUD + render preview).
    #[tool(
        description = "Manage template profiles. List accepts limit/offset/cursor: follow next_cursor even on empty pages, preserving limit/offset. Actions: list, get, create, update, delete, render. id for get/update/delete; data JSON for create/update/render."
    )]
    async fn manage_template_profiles(
        &self,
        Parameters(p): Parameters<ManageTemplateProfilesParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => match self
                .ops
                .list_profiles_page(&acteon_ops::acteon_client::TemplateQuery {
                    limit: p.limit,
                    offset: p.offset,
                    cursor: p.cursor,
                })
                .await
            {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "get" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for get"))?;
                match self.ops.get_profile(id).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req = build_create_profile(&data)?;
                match self.ops.create_profile(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "update" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for update"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let update = build_update_profile(&data);
                match self.ops.update_profile(id, &update).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for delete"))?;
                match self.ops.delete_profile(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Template profile '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "render" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for render"))?;
                let req = build_render_preview(&data)?;
                match self.ops.render_preview(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete, render"
            ))])),
        }
    }

    /// Manage WASM plugins (list, delete).
    #[tool(description = "Manage WASM plugins. Actions: list, delete. Provide 'name' for delete.")]
    async fn manage_plugins(
        &self,
        Parameters(p): Parameters<ManagePluginsParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => match self.ops.list_plugins().await {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "delete" => {
                let name = p
                    .name
                    .as_deref()
                    .ok_or_else(|| mcp_err("'name' is required for delete"))?;
                match self.ops.delete_plugin(name).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Plugin '{name}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, delete"
            ))])),
        }
    }

    /// Manage event groups (list, get, flush).
    #[tool(
        description = "Manage event groups. Actions: list, get, flush. Provide 'key' for get/flush."
    )]
    async fn manage_groups(
        &self,
        Parameters(p): Parameters<ManageGroupsParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => match self.ops.list_groups().await {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "get" => {
                let key = p
                    .key
                    .as_deref()
                    .ok_or_else(|| mcp_err("'key' is required for get"))?;
                match self.ops.get_group(key).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "flush" => {
                let key = p
                    .key
                    .as_deref()
                    .ok_or_else(|| mcp_err("'key' is required for flush"))?;
                match self.ops.flush_group(key).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, flush"
            ))])),
        }
    }

    /// Manage silences (CRUD).
    #[tool(
        description = "Manage silences — time-bounded label-pattern mutes that suppress dispatched actions. Actions: list, get, create, update, delete. Provide include_expired for list; id for get/update/delete; data JSON for create/update. Create data must include: matchers (array of {name, value, op}), comment, and either ends_at or duration_seconds. Update data may include ends_at and comment."
    )]
    async fn manage_silences(
        &self,
        Parameters(p): Parameters<ManageSilencesParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => {
                let query = ListSilencesQuery {
                    include_expired: p.include_expired.unwrap_or(false),
                    limit: p.limit,
                    offset: p.offset,
                    cursor: p.cursor.clone(),
                };
                match self.ops.list_silences(&query).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "get" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for get"))?;
                match self.ops.get_silence(id).await {
                    Ok(Some(resp)) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Ok(None) => Ok(CallToolResult::error(vec![Content::text(format!(
                        "Silence not found: {id}"
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req = build_create_silence(&data)?;
                match self.ops.create_silence(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "update" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for update"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let update = build_update_silence(&data)?;
                match self.ops.update_silence(id, &update).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let id =
                    p.id.as_deref()
                        .ok_or_else(|| mcp_err("'id' is required for delete"))?;
                match self.ops.delete_silence(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Silence '{id}' expired."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete"
            ))])),
        }
    }

    /// Inspect and explicitly recover retained dead letters.
    #[tool(
        description = "Inspect and recover retained dead letters: stats, list, get, claim, replay, acknowledge, discard, resolve. Reuse a claim request_id after a lost response. Replay uses current admission; a recorded result is not necessarily provider success. Never resend an uncertain attempt: inspect and resolve with independent evidence. Drain is removed."
    )]
    async fn manage_dlq(
        &self,
        Parameters(p): Parameters<ManageDlqParams>,
    ) -> Result<CallToolResult, McpError> {
        let result = crate::dlq::manage(&self.ops, p).await;
        match result {
            Ok(value) => Ok(CallToolResult::success(vec![Content::text(
                serde_json::to_string_pretty(&value).map_err(mcp_err)?,
            )])),
            Err(error) => Ok(CallToolResult::error(vec![Content::text(error)])),
        }
    }

    /// Check compliance status or verify audit hash chain integrity.
    #[tool(
        description = "Check compliance status or verify audit hash chain integrity. Actions: status (default), verify (requires data with VerifyHashChainRequest)."
    )]
    async fn compliance_status(
        &self,
        Parameters(p): Parameters<ComplianceStatusParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "status" => match self.ops.get_compliance_status().await {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "verify" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for verify"))?;
                let req: VerifyHashChainRequest = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                match self.ops.verify_audit_chain(&req).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: status, verify"
            ))])),
        }
    }

    /// Get health status for all configured providers.
    #[tool(
        description = "Get health status, latency metrics, and circuit breaker state for all configured providers."
    )]
    async fn provider_health(
        &self,
        Parameters(_p): Parameters<ProviderHealthParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.list_provider_health().await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// List pending approvals in the authenticated context.
    #[tool(description = "List pending approval requests in the authenticated context.")]
    async fn list_approvals(
        &self,
        Parameters(_p): Parameters<ListApprovalsParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.list_approvals().await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }
}
