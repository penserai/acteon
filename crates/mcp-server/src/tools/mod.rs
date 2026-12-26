//! MCP tool definitions for Acteon.
//!
//! Each tool maps to one or more operations on the Acteon gateway
//! via the HTTP client.

mod bus;
mod helpers;
mod management;
mod params;

pub use params::*;

use acteon_ops::acteon_client::{AuditQuery, EventQuery, RecurringFilter, ReplayQuery};
use acteon_ops::acteon_core::ActionRequest;
use acteon_ops::test_rules;
use rmcp::{
    ErrorData as McpError,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock as Content},
    tool, tool_router,
};

use crate::server::ActeonMcpServer;
use helpers::mcp_err;

#[tool_router]
impl ActeonMcpServer {
    /// Build the tool router. Exposed as `pub(crate)` so `server.rs` can call it.
    pub(crate) fn create_tool_router() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        Self::tool_router() + Self::management_tool_router() + Self::bus_tool_router()
    }

    /// Send a new action through the Acteon gateway. Supports dry-run mode
    /// to preview rule evaluation without side effects.
    #[tool(
        description = "Dispatch an action through Acteon (send notifications, trigger workflows). Set dry_run=true to preview without executing."
    )]
    async fn dispatch(
        &self,
        Parameters(p): Parameters<DispatchParams>,
    ) -> Result<CallToolResult, McpError> {
        let options = acteon_ops::DispatchOptions {
            metadata: p.metadata,
            dry_run: p.dry_run,
        };

        match self
            .ops
            .dispatch(p.provider, p.action_type, p.payload, options)
            .await
        {
            Ok(o) => {
                let json = serde_json::to_string_pretty(&o).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Dispatch a batch of actions through the gateway.
    #[tool(
        description = "Dispatch multiple actions in a single batch. Each element in 'actions' is a full action JSON object. Set dry_run=true to preview."
    )]
    async fn batch_dispatch(
        &self,
        Parameters(p): Parameters<BatchDispatchParams>,
    ) -> Result<CallToolResult, McpError> {
        let actions: Vec<ActionRequest> = p
            .actions
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| mcp_err(format!("failed to parse actions: {e}")))?;

        match self.ops.dispatch_batch(&actions, p.dry_run).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Search the audit trail for historical events. Returns recent dispatch
    /// records filtered by provider, action type, or outcome.
    #[tool(
        description = "Query the audit trail for historical dispatch records. Filter by provider, action_type, or outcome."
    )]
    async fn query_audit(
        &self,
        Parameters(p): Parameters<QueryAuditParams>,
    ) -> Result<CallToolResult, McpError> {
        let query = AuditQuery {
            provider: p.provider,
            action_type: p.action_type,
            outcome: p.outcome,
            limit: Some(p.limit.unwrap_or(20)),
            offset: None,
            cursor: p.cursor,
        };

        match self.ops.query_audit(query).await {
            Ok(page) => {
                let json = serde_json::to_string_pretty(&page).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Get a single audit record by action ID.
    #[tool(description = "Retrieve a single audit record by its action ID.")]
    async fn get_audit_record(
        &self,
        Parameters(p): Parameters<GetAuditRecordParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.get_audit_record(&p.action_id).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Replay a single action from the audit trail.
    #[tool(description = "Replay a previously dispatched action by its action ID.")]
    async fn replay_action(
        &self,
        Parameters(p): Parameters<ReplayActionParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.replay_action(&p.action_id).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Replay multiple actions matching a query filter.
    #[tool(
        description = "Replay multiple actions from the audit trail matching optional filters (provider, action_type, limit)."
    )]
    async fn replay_audit(
        &self,
        Parameters(p): Parameters<ReplayAuditParams>,
    ) -> Result<CallToolResult, McpError> {
        let query = ReplayQuery {
            provider: p.provider,
            action_type: p.action_type,
            outcome: None,
            verdict: None,
            matched_rule: None,
            from: None,
            to: None,
            limit: p.limit,
        };

        match self.ops.replay_audit(query).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// List all loaded routing rules. Shows rule name, priority, enabled
    /// status, and description.
    #[tool(description = "List all active routing and filtering rules loaded in the gateway.")]
    async fn list_rules(
        &self,
        Parameters(_p): Parameters<ListRulesParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.list_rules().await {
            Ok(rules) => {
                let json = serde_json::to_string_pretty(&rules).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Reload rules from the configured rule source.
    #[tool(description = "Reload all routing rules from the YAML directory or configured source.")]
    async fn reload_rules(
        &self,
        Parameters(_p): Parameters<ReloadRulesParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.reload_rules().await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Run a test action through the rule engine without side effects.
    /// Returns a full per-rule evaluation trace showing which rules
    /// matched, were skipped, or errored.
    #[tool(
        description = "Evaluate rules against a test action (rule playground). Returns a detailed per-rule trace without executing anything."
    )]
    async fn evaluate_rules(
        &self,
        Parameters(p): Parameters<EvaluateRulesParams>,
    ) -> Result<CallToolResult, McpError> {
        match self
            .ops
            .evaluate_rules(p.provider, p.action_type, p.payload, p.include_disabled)
            .await
        {
            Ok(trace) => {
                let json = serde_json::to_string_pretty(&trace).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Transition a stateful event to a new state (e.g. acknowledge,
    /// resolve, investigate).
    #[tool(
        description = "Manage a stateful event: transition its state (e.g. 'acknowledged', 'resolved', 'investigating')."
    )]
    async fn manage_event(
        &self,
        Parameters(p): Parameters<ManageEventParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.transition_event(p.fingerprint, p.action).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// List stateful events in the authenticated context, optionally
    /// filtered by state.
    #[tool(
        description = "List one bounded page of stateful events in the authenticated context. Follow next_cursor even on empty pages, preserving status and limit."
    )]
    async fn list_events(
        &self,
        Parameters(p): Parameters<ListEventsParams>,
    ) -> Result<CallToolResult, McpError> {
        let query = EventQuery {
            status: p.status,
            limit: p.limit,
            cursor: p.cursor,
        };

        match self.ops.list_events(query).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// List action chains (multi-step workflows) for a tenant.
    #[tool(
        description = "List action chains (multi-step workflows) in the authenticated context. Optionally filter by status."
    )]
    async fn list_chains(
        &self,
        Parameters(p): Parameters<ListChainsParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.list_chains(p.status).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Get the full details of a chain instance.
    #[tool(description = "Get the full details of a chain instance by ID.")]
    async fn get_chain(
        &self,
        Parameters(p): Parameters<GetChainParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.get_chain(&p.chain_id).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Get per-step execution history with retry attempts for a chain.
    #[tool(
        description = "Get the execution history of a chain, showing all retry attempts per step. Useful for debugging failed steps and understanding retry behavior."
    )]
    async fn get_chain_history(
        &self,
        Parameters(p): Parameters<GetChainHistoryParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.get_chain_history(&p.chain_id).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Cancel a running chain.
    #[tool(description = "Cancel a running chain by ID with an optional reason.")]
    async fn cancel_chain(
        &self,
        Parameters(p): Parameters<CancelChainParams>,
    ) -> Result<CallToolResult, McpError> {
        match self
            .ops
            .cancel_chain(&p.chain_id, p.reason.as_deref(), p.cancelled_by.as_deref())
            .await
        {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Get the DAG visualization for a chain instance or definition.
    #[tool(
        description = "Get the DAG (directed acyclic graph) for a chain. Provide chain_id for an instance, or name for a definition."
    )]
    async fn get_chain_dag(
        &self,
        Parameters(p): Parameters<GetChainDagParams>,
    ) -> Result<CallToolResult, McpError> {
        let result = if let Some(ref chain_id) = p.chain_id {
            self.ops.get_chain_dag(chain_id).await
        } else if let Some(ref name) = p.name {
            self.ops.get_chain_definition_dag(name).await
        } else {
            return Ok(CallToolResult::error(vec![Content::text(
                "Either 'chain_id' or 'name' must be provided.",
            )]));
        };

        match result {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Manage chain definitions (list, get, put, delete).
    #[tool(
        description = "Manage chain definitions. Actions: list, get, put (create/update), delete. Provide 'name' for get/put/delete, 'config' JSON for put."
    )]
    async fn manage_chain_definitions(
        &self,
        Parameters(p): Parameters<ManageChainDefinitionsParams>,
    ) -> Result<CallToolResult, McpError> {
        match p.action.as_str() {
            "list" => match self.ops.list_chain_definitions().await {
                Ok(resp) => {
                    let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                    Ok(CallToolResult::success(vec![Content::text(json)]))
                }
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
            },
            "get" => {
                let name = p
                    .name
                    .as_deref()
                    .ok_or_else(|| mcp_err("'name' is required for get"))?;
                match self.ops.get_chain_definition(name).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "put" => {
                let name = p
                    .name
                    .as_deref()
                    .ok_or_else(|| mcp_err("'name' is required for put"))?;
                let config = p
                    .config
                    .as_ref()
                    .ok_or_else(|| mcp_err("'config' is required for put"))?;
                match self.ops.put_chain_definition(name, config).await {
                    Ok(resp) => {
                        let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                        Ok(CallToolResult::success(vec![Content::text(json)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "delete" => {
                let name = p
                    .name
                    .as_deref()
                    .ok_or_else(|| mcp_err("'name' is required for delete"))?;
                match self.ops.delete_chain_definition(name).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Chain definition '{name}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, put, delete"
            ))])),
        }
    }

    /// Enable or disable a routing rule by name.
    #[tool(description = "Enable or disable a routing rule by name.")]
    async fn set_rule_enabled(
        &self,
        Parameters(p): Parameters<SetRuleEnabledParams>,
    ) -> Result<CallToolResult, McpError> {
        match self
            .ops
            .set_rule_enabled(p.rule_name.clone(), p.enabled)
            .await
        {
            Ok(()) => {
                let state = if p.enabled { "enabled" } else { "disabled" };
                Ok(CallToolResult::success(vec![Content::text(format!(
                    "Rule '{}' is now {state}.",
                    p.rule_name
                ))]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Check gateway health and service status.
    #[tool(description = "Check if the Acteon gateway is healthy and responding.")]
    async fn check_health(&self) -> Result<CallToolResult, McpError> {
        match self.ops.health().await {
            Ok(true) => Ok(CallToolResult::success(vec![Content::text(
                "Acteon gateway is healthy.",
            )])),
            Ok(false) => Ok(CallToolResult::error(vec![Content::text(
                "Acteon gateway returned unhealthy status.",
            )])),
            Err(e) => Ok(CallToolResult::error(vec![Content::text(format!(
                "Failed to reach gateway: {e}"
            ))])),
        }
    }

    /// List recurring actions for a tenant.
    #[tool(description = "List recurring actions (scheduled jobs) in the authenticated context.")]
    async fn list_recurring_actions(
        &self,
        Parameters(p): Parameters<ListRecurringParams>,
    ) -> Result<CallToolResult, McpError> {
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

    /// List active event groups.
    #[tool(description = "List active event groups (batched notifications).")]
    async fn list_groups(
        &self,
        Parameters(_p): Parameters<ListGroupsParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.list_groups().await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// List tenant quotas.
    #[tool(
        description = "List one bounded quota page in the credential scope. Follow next_cursor even on empty pages, preserving provider, principal, limit and offset."
    )]
    async fn list_quotas(
        &self,
        Parameters(p): Parameters<ListQuotasParams>,
    ) -> Result<CallToolResult, McpError> {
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

    /// List data retention policies.
    #[tool(
        description = "List one bounded page of retention policies in the credential scope. Follow next_cursor even if policies is empty, preserving limit and offset."
    )]
    async fn list_retention(
        &self,
        Parameters(p): Parameters<ListRetentionParams>,
    ) -> Result<CallToolResult, McpError> {
        match self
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
        }
    }

    /// List circuit breaker statuses.
    #[tool(description = "List all circuit breakers and their current status (Open/Closed).")]
    async fn list_circuit_breakers(
        &self,
        Parameters(_p): Parameters<ListCircuitBreakersParams>,
    ) -> Result<CallToolResult, McpError> {
        match self.ops.list_circuit_breakers().await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Run a test suite of rule fixtures against the gateway and return
    /// pass/fail results for each test case.
    #[tool(
        description = "Run a test suite of rule fixtures against the gateway. Returns pass/fail results for each test case."
    )]
    async fn test_rules(
        &self,
        Parameters(p): Parameters<TestRulesParams>,
    ) -> Result<CallToolResult, McpError> {
        const MAX_FIXTURE_BYTES: u64 = 1024 * 1024;

        let canonical_path = tokio::fs::canonicalize(&p.fixtures_path)
            .await
            .map_err(|e| mcp_err(format!("failed to resolve {}: {e}", p.fixtures_path)))?;

        if let Some(ref root) = self.fixtures_dir {
            let canonical_root = tokio::fs::canonicalize(root).await.map_err(|e| {
                mcp_err(format!(
                    "failed to resolve configured fixtures directory {}: {e}",
                    root.display()
                ))
            })?;
            if !canonical_path.starts_with(&canonical_root) {
                return Err(mcp_err(format!(
                    "fixtures_path {} is outside the allowed fixtures directory",
                    p.fixtures_path
                )));
            }
        }

        let meta = tokio::fs::metadata(&canonical_path)
            .await
            .map_err(|e| mcp_err(format!("failed to stat {}: {e}", p.fixtures_path)))?;
        if !meta.is_file() {
            return Err(mcp_err(format!(
                "fixtures_path {} must be a regular file",
                p.fixtures_path
            )));
        }
        if meta.len() > MAX_FIXTURE_BYTES {
            return Err(mcp_err(format!(
                "fixtures_path {} ({} bytes) exceeds maximum of {MAX_FIXTURE_BYTES} bytes",
                p.fixtures_path,
                meta.len()
            )));
        }

        let yaml = tokio::fs::read_to_string(&canonical_path)
            .await
            .map_err(|e| mcp_err(format!("failed to read {}: {e}", p.fixtures_path)))?;

        let fixture_file = test_rules::parse_fixture(&yaml).map_err(mcp_err)?;

        match test_rules::run_test_suite(&self.ops, &fixture_file, p.filter.as_deref()).await {
            Ok(summary) => {
                let json = serde_json::to_string_pretty(&summary).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }

    /// Query aggregated action analytics (volume, latency, error rate, etc.).
    #[tool(
        description = "Query aggregated action analytics. Metrics: volume, outcome_breakdown, top_action_types, latency, error_rate."
    )]
    async fn query_analytics(
        &self,
        Parameters(p): Parameters<QueryAnalyticsParams>,
    ) -> Result<CallToolResult, McpError> {
        let metric = match p.metric.as_str() {
            "volume" => acteon_core::AnalyticsMetric::Volume,
            "outcome_breakdown" => acteon_core::AnalyticsMetric::OutcomeBreakdown,
            "top_action_types" => acteon_core::AnalyticsMetric::TopActionTypes,
            "latency" => acteon_core::AnalyticsMetric::Latency,
            "error_rate" => acteon_core::AnalyticsMetric::ErrorRate,
            other => {
                return Ok(CallToolResult::error(vec![Content::text(format!(
                    "Unknown metric: {other}. Valid: volume, outcome_breakdown, top_action_types, latency, error_rate"
                ))]));
            }
        };

        let interval = match p.interval.as_deref() {
            Some("hourly") => acteon_core::AnalyticsInterval::Hourly,
            Some("weekly") => acteon_core::AnalyticsInterval::Weekly,
            Some("monthly") => acteon_core::AnalyticsInterval::Monthly,
            _ => acteon_core::AnalyticsInterval::Daily,
        };

        let from = p
            .from
            .as_deref()
            .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok());
        let to =
            p.to.as_deref()
                .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok());

        let query = acteon_ops::acteon_client::AnalyticsQuery {
            metric,

            provider: p.provider,
            action_type: p.action_type,
            outcome: p.outcome,
            interval,
            from,
            to,
            group_by: p.group_by,
            top_n: p.top_n,
        };

        match self.ops.query_analytics(query).await {
            Ok(resp) => {
                let json = serde_json::to_string_pretty(&resp).map_err(mcp_err)?;
                Ok(CallToolResult::success(vec![Content::text(json)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
        }
    }
}
