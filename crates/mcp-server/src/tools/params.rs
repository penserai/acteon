use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DispatchParams {
    /// Target provider name (e.g. "slack", "email", "webhook").
    pub provider: String,
    /// Action type discriminator (e.g. `send_alert`, `create_ticket`).
    pub action_type: String,
    /// JSON payload for the provider.
    pub payload: serde_json::Value,
    /// Optional metadata labels.
    #[serde(default)]
    pub metadata: std::collections::HashMap<String, String>,
    /// When true, evaluate rules without executing the action.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BatchDispatchParams {
    /// Array of action JSON objects to dispatch.
    pub actions: Vec<serde_json::Value>,
    /// When true, evaluate rules without executing the actions.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct QueryAuditParams {
    /// Filter by provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Filter by action type.
    #[serde(default)]
    pub action_type: Option<String>,
    /// Filter by outcome (e.g. "executed", "suppressed", "failed").
    #[serde(default)]
    pub outcome: Option<String>,
    /// Maximum number of records (default 20).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Opaque pagination cursor returned by the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListRulesParams {
    // Currently no parameters — lists all rules.
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReloadRulesParams {
    // No parameters needed.
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EvaluateRulesParams {
    /// Provider.
    pub provider: String,
    /// Action type.
    pub action_type: String,
    /// JSON payload to evaluate against rules.
    pub payload: serde_json::Value,
    /// Include disabled rules in the trace.
    #[serde(default)]
    pub include_disabled: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageEventParams {
    /// Event fingerprint.
    pub fingerprint: String,
    /// Target state: "acknowledged", "resolved", "investigating", etc.
    pub action: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListEventsParams {
    /// Filter by state (e.g. "open", "acknowledged").
    #[serde(default)]
    pub status: Option<String>,
    /// Maximum number of events to return.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Opaque continuation; preserve status and limit, even on empty pages.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListChainsParams {
    /// Optional status filter (e.g. "running", "completed").
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SetRuleEnabledParams {
    /// Rule name.
    pub rule_name: String,
    /// Set to true to enable, false to disable.
    pub enabled: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListRecurringParams {
    /// Optional status filter: "active" or "paused".
    #[serde(default)]
    pub status: Option<String>,
    /// Maximum number of results (1..=100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Number of results to skip across pages.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Continuation cursor from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListGroupsParams {
    // Currently no filters exposed by client list_groups.
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListQuotasParams {
    /// Filter by provider scope: pass `"generic"` to match only
    /// policies with no provider scope, or a provider name (e.g.
    /// `"slack"`) to match only per-provider policies for that
    /// provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Filter by principal (caller) scope: pass `"any"` to match
    /// only policies with no principal scope, or a caller id to
    /// match only policies scoped to that caller.
    #[serde(default)]
    pub principal: Option<String>,
    /// Candidate page size (1..=100); keep unchanged with cursor.
    pub limit: Option<usize>,
    /// Matching rows to skip across pages; keep unchanged with cursor.
    pub offset: Option<usize>,
    /// Follow continuation even on empty pages; preserve all filters.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListRetentionParams {
    /// Maximum candidates per page (1..=100). Keep unchanged with cursor.
    pub limit: Option<usize>,
    /// Results to skip across pages. Keep unchanged with cursor.
    pub offset: Option<usize>,
    /// Follow `next_cursor` even when the prior page has no policies.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListCircuitBreakersParams {
    // No params.
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct QueryAnalyticsParams {
    /// Metric to compute: `volume`, `outcome_breakdown`, `top_action_types`, `latency`, `error_rate`.
    pub metric: String,
    /// Filter by provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Filter by action type.
    #[serde(default)]
    pub action_type: Option<String>,
    /// Filter by outcome.
    #[serde(default)]
    pub outcome: Option<String>,
    /// Time interval: "hourly", "daily", "weekly", "monthly" (default "daily").
    #[serde(default)]
    pub interval: Option<String>,
    /// Start of time range (RFC 3339).
    #[serde(default)]
    pub from: Option<String>,
    /// End of time range (RFC 3339).
    #[serde(default)]
    pub to: Option<String>,
    /// Dimension to group by (e.g. `provider`, `action_type`, `outcome`).
    #[serde(default)]
    pub group_by: Option<String>,
    /// Number of top entries for `top_action_types` (default 10).
    #[serde(default)]
    pub top_n: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageCircuitBreakerParams {
    /// Provider name.
    pub provider: String,
    /// Action: "trip" (open) or "reset" (close).
    pub action: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TestRulesParams {
    /// Path to a YAML test-fixture file.
    pub fixtures_path: String,
    /// Only run tests whose name contains this substring.
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetAuditRecordParams {
    /// The action ID of the audit record to retrieve.
    pub action_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReplayActionParams {
    /// The action ID to replay from the audit trail.
    pub action_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReplayAuditParams {
    /// Filter by provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Filter by action type.
    #[serde(default)]
    pub action_type: Option<String>,
    /// Maximum number of actions to replay.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetChainParams {
    /// Chain instance ID.
    pub chain_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetChainHistoryParams {
    /// Chain instance ID.
    pub chain_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CancelChainParams {
    /// Chain instance ID.
    pub chain_id: String,
    /// Optional cancellation reason.
    #[serde(default)]
    pub reason: Option<String>,
    /// Optional identifier of who cancelled.
    #[serde(default)]
    pub cancelled_by: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetChainDagParams {
    /// Chain instance ID (provide this OR name, not both).
    #[serde(default)]
    pub chain_id: Option<String>,
    /// Chain definition name (provide this OR `chain_id`, not both).
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageChainDefinitionsParams {
    /// Action to perform: "list", "get", "put", "delete".
    pub action: String,
    /// Chain definition name (required for get, put, delete).
    #[serde(default)]
    pub name: Option<String>,
    /// Chain configuration JSON (required for put).
    #[serde(default)]
    pub config: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageRecurringParams {
    /// Action to perform: "list", "get", "create", "update", "delete", "pause", "resume".
    pub action: String,
    /// Recurring action ID (required for get, update, delete, pause, resume).
    #[serde(default)]
    pub id: Option<String>,
    /// Status filter for list (e.g. "active", "paused").
    #[serde(default)]
    pub status: Option<String>,
    /// Maximum number of results (1..=100) for list.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Number of results to skip across pages for list.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Continuation cursor from the previous page for list.
    #[serde(default)]
    pub cursor: Option<String>,
    /// JSON data for create or update operations.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageQuotasParams {
    /// Action to perform: "list", "get", "create", "update", "delete", "usage".
    pub action: String,
    /// Quota ID (required for get, update, delete, usage).
    #[serde(default)]
    pub id: Option<String>,
    /// Provider scope filter for list: `"generic"` matches
    /// policies without a provider scope; any other value matches
    /// only per-provider policies for that provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Principal (caller) scope filter for list: `"any"` matches
    /// policies without a principal scope; any other value matches
    /// only policies scoped to that caller.
    #[serde(default)]
    pub principal: Option<String>,
    /// JSON data for create or update operations.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
    /// Candidate page size (1..=100); keep unchanged with cursor.
    pub limit: Option<usize>,
    /// Matching rows to skip across pages; keep unchanged with cursor.
    pub offset: Option<usize>,
    /// Follow continuation even on empty pages; preserve all filters.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageRetentionParams {
    /// Action to perform: "list", "get", "create", "update", "delete".
    pub action: String,
    /// Retention policy ID (required for get, update, delete).
    #[serde(default)]
    pub id: Option<String>,
    /// JSON data for create or update operations.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
    /// List page size (1..=100); keep unchanged with cursor.
    pub limit: Option<usize>,
    /// List offset; keep unchanged with cursor.
    pub offset: Option<usize>,
    /// List continuation; follow even when policies is empty.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageTemplatesParams {
    /// Action to perform: "list", "get", "create", "update", "delete".
    pub action: String,
    /// Template ID (required for get, update, delete).
    #[serde(default)]
    pub id: Option<String>,
    /// JSON data for create or update operations.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
    /// List page limit (1..=100).
    pub limit: Option<usize>,
    /// List offset; preserve with cursor.
    pub offset: Option<usize>,
    /// Continuation; follow even when this page is empty.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageTemplateProfilesParams {
    /// Action to perform: "list", "get", "create", "update", "delete", "render".
    pub action: String,
    /// Profile ID (required for get, update, delete).
    #[serde(default)]
    pub id: Option<String>,
    /// JSON data for create, update, or render operations.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
    /// List page limit (1..=100).
    pub limit: Option<usize>,
    /// List offset; preserve with cursor.
    pub offset: Option<usize>,
    /// Continuation; follow even when this page is empty.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManagePluginsParams {
    /// Action to perform: "list", "delete".
    pub action: String,
    /// Plugin name (required for delete).
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageGroupsParams {
    /// Action to perform: "list", "get", "flush".
    pub action: String,
    /// Group key (required for get, flush).
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageSilencesParams {
    /// Action to perform: "list", "get", "create", "update", "delete".
    pub action: String,
    /// Silence ID (required for get, update, delete).
    #[serde(default)]
    pub id: Option<String>,
    /// Include expired silences in list (defaults to false).
    #[serde(default)]
    pub include_expired: Option<bool>,
    /// Maximum number of results (1..=100) for list.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Number of results to skip across pages for list.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Continuation cursor from the previous page for list.
    #[serde(default)]
    pub cursor: Option<String>,
    /// JSON data for create or update operations.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageDlqParams {
    /// Action: stats, list, get, claim, replay, acknowledge, discard, resolve.
    pub action: String,
    /// Stable dead-letter ID for entry operations.
    pub id: Option<String>,
    /// Request JSON. List: `cursor/limit/include_resolved`; claim: `request_id` UUID and `lease_seconds`;
    /// replay: `claim_token`; acknowledge: `claim_token/receipt`; discard: `claim_token/reason`;
    /// resolve: `attempt_id/resolution/evidence`. Resolution never dispatches.
    pub data: Option<serde_json::Value>,
    /// Current execution permit references for replay (`id`, `accepted_revision`).
    pub permits: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ComplianceStatusParams {
    /// Action to perform: "status" (default) or "verify".
    #[serde(default = "default_status_action")]
    pub action: String,
    /// JSON data for verify action (`VerifyHashChainRequest`).
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

fn default_status_action() -> String {
    "status".to_string()
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProviderHealthParams {
    // No params.
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListApprovalsParams {}

// ---------------------------------------------------------------------------
// Agentic bus parameter types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageBusTopicsParams {
    /// Action: "list", "create", "delete", "publish".
    pub action: String,
    /// Full Kafka topic name (`namespace.tenant.name`) — required for delete.
    #[serde(default)]
    pub kafka_name: Option<String>,
    /// JSON body — `CreateBusTopic` for create, `PublishBusMessage` for publish.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageBusSubscriptionsParams {
    /// Action: "list", "create", "delete", "lag", "ack".
    pub action: String,
    /// Subscription id — required for delete, lag, ack.
    #[serde(default)]
    pub id: Option<String>,
    /// Topic filter for list.
    #[serde(default)]
    pub topic: Option<String>,
    /// Partition for ack.
    #[serde(default)]
    pub partition: Option<i32>,
    /// Offset for ack.
    #[serde(default)]
    pub offset: Option<i64>,
    /// JSON body — `CreateSubscription` for create.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageBusSchemasParams {
    /// Action: "list", "versions", "get", "register", "delete", "bind", "unbind".
    pub action: String,
    /// Schema subject — required for versions, get, delete, bind.
    #[serde(default)]
    pub subject: Option<String>,
    /// Schema version (numeric for delete/bind, "latest" or string for get).
    #[serde(default)]
    pub version: Option<serde_json::Value>,
    /// Topic logical name — required for bind, unbind.
    #[serde(default)]
    pub topic: Option<String>,
    /// `latest_only` filter for list.
    #[serde(default)]
    pub latest_only: Option<bool>,
    /// JSON body — `RegisterBusSchema` for register.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageBusAgentsParams {
    /// Action: "list", "get", "register", "update", "delete", "heartbeat", "send".
    pub action: String,
    /// Agent id — required for get, update, delete, heartbeat, send.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Capability filter for list.
    #[serde(default)]
    pub capability: Option<String>,
    /// Status filter for list (`online`, `idle`, `offline`).
    #[serde(default)]
    pub status: Option<String>,
    /// JSON body — `RegisterBusAgent` for register, `UpdateBusAgent` for update,
    /// `SendToBusAgent` for send.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageBusConversationsParams {
    /// Action: "list", "get", "create", "update", "delete", "transition", "append", "replay".
    pub action: String,
    /// Conversation id — required for get, update, delete, transition, append, replay.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// State filter for list (`active`, `resolved`, `archived`).
    #[serde(default)]
    pub state: Option<String>,
    /// Participant filter for list.
    #[serde(default)]
    pub participant: Option<String>,
    /// Transition for transition action (`resolve`, `reopen`, `archive`).
    #[serde(default)]
    pub transition: Option<String>,
    /// JSON body — `RegisterBusConversation` for create, `UpdateBusConversation` for
    /// update, `AppendBusConversationMessage` for append, `ReplayBusConversationParams`
    /// for replay.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BusToolCallParams {
    /// Action: `post`, `post_result`, `lookup`.
    pub action: String,
    /// Conversation id — required for `post`, `post_result`, `lookup`.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// Call id — required for `lookup`; appears inside `data` for `post` and `post_result`.
    #[serde(default)]
    pub call_id: Option<String>,
    /// Resume cursor from a prior post receipt — strongly recommended for `lookup`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Lookup deadline (ms). Default 5000, max 30000.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// JSON body — `PostBusToolCall` for `post`, `PostBusToolResult` for `post_result`.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BusStreamParams {
    /// Action: `chunk`, `end`, `consume_url`.
    pub action: String,
    pub conversation_id: String,
    /// Stream id — required for `consume_url`; appears inside `data` for `chunk` and `end`.
    #[serde(default)]
    pub stream_id: Option<String>,
    /// JSON body — `PostBusStreamChunk` for chunk, `PostBusStreamEnd` for end.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageBusApprovalsParams {
    /// Action: "list", "get", "approve", "reject".
    pub action: String,
    /// Approval id — required for get, approve, reject.
    #[serde(default)]
    pub approval_id: Option<String>,
    /// Status filter for list (`pending`, `approved`, `rejected`, `expired`).
    #[serde(default)]
    pub status: Option<String>,
    /// Conversation id filter for list.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// JSON body — `BusApprovalDecisionRequest` for approve, reject.
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}
