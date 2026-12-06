use super::*;

/// Request body for creating a bus topic.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CreateBusTopic {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partitions: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replication_factor: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusTopic {
    pub name: String,
    pub namespace: String,
    pub tenant: String,
    pub kafka_name: String,
    pub partitions: i32,
    pub replication_factor: i16,
    #[serde(default)]
    pub retention_ms: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
    #[serde(default)]
    pub schema_subject: Option<String>,
    #[serde(default)]
    pub schema_version: Option<i32>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListBusTopicsResponse {
    pub topics: Vec<BusTopic>,
    pub count: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct BusTopicFilter {}

/// Envelope handed to [`ActeonClient::publish_message`].
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PublishBusMessage {
    /// Full topic identifier returned by the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishReceipt {
    pub topic: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: String,
}

// ----- Phase 2: subscriptions -----

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CreateSubscription {
    pub id: String,
    pub topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starting_offset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_mode: Option<String>,
    #[serde(default)]
    pub receipt_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dead_letter_topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusSubscription {
    pub id: String,
    pub topic: String,
    pub namespace: String,
    pub tenant: String,
    pub starting_offset: String,
    pub ack_mode: String,
    #[serde(default)]
    pub receipt_required: bool,
    #[serde(default)]
    pub consumer_group: String,
    #[serde(default)]
    pub dead_letter_topic: Option<String>,
    pub ack_timeout_ms: u64,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListBusSubscriptionsResponse {
    pub subscriptions: Vec<BusSubscription>,
    pub count: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct BusSubscriptionFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct AckOffset {
    pub partition: i32,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LagPartition {
    pub partition: i32,
    pub committed: i64,
    pub high_water_mark: i64,
    pub lag: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusLag {
    pub subscription_id: String,
    pub topic: String,
    pub partitions: Vec<LagPartition>,
    pub total_lag: i64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct DeadLetterRequest {
    pub partition: i32,
    pub offset: i64,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadLetterReceipt {
    pub dlq_topic: String,
    pub partition: i32,
    pub offset: i64,
}

// ----- Phase 3: DTOs -----

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RegisterBusSchema {
    pub subject: String,
    pub body: serde_json::Value,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusSchema {
    pub subject: String,
    pub version: i32,
    pub namespace: String,
    pub tenant: String,
    pub body: serde_json::Value,
    #[serde(default)]
    pub labels: HashMap<String, String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListBusSchemasResponse {
    pub schemas: Vec<BusSchema>,
    pub count: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct BusSchemaFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub latest_only: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct BindTopicSchemaRequest {
    pub(super) subject: String,
    pub(super) version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindTopicSchemaResponse {
    pub topic: String,
    pub subject: String,
    pub version: i32,
}

/// Typed publish envelope consumed by
/// [`ActeonClient::publish_typed`]. Borrow-based to avoid clones when
/// the caller already has a typed value.
#[derive(Debug)]
pub struct PublishTyped<'a, T: serde::Serialize> {
    pub value: &'a T,
    pub topic: Option<&'a str>,
    pub name: Option<&'a str>,
    pub key: Option<&'a str>,
    pub headers: BTreeMap<String, String>,
}

// ----- Phase 4: agent DTOs -----

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RegisterBusAgent {
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inbox_topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

/// `inbox_topic` is intentionally absent — once an agent is
/// registered, its inbox is fixed. Migrating to a different topic
/// would orphan in-flight messages; delete and re-register if you
/// need a different inbox.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UpdateBusAgent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_ttl_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusAgent {
    pub agent_id: String,
    pub namespace: String,
    pub tenant: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub inbox_topic: String,
    pub heartbeat_ttl_ms: i64,
    #[serde(default)]
    pub last_heartbeat_at: Option<String>,
    pub status: String,
    /// Operator lifecycle state — `"active"`, `"suspended"`, or
    /// `"banned"`. Defaults to `"active"` (via `#[serde(default)]`)
    /// for backward compatibility with server responses that
    /// pre-date the admin-state surface.
    #[serde(default = "default_admin_state")]
    pub admin_state: String,
    #[serde(default)]
    pub admin_reason: Option<String>,
    #[serde(default)]
    pub admin_set_by: Option<String>,
    #[serde(default)]
    pub admin_set_at: Option<String>,
    #[serde(default)]
    pub admin_expires_at: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_admin_state() -> String {
    "active".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListBusAgentsResponse {
    pub agents: Vec<BusAgent>,
    pub count: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct BusAgentFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Filter by operator admin state (`"active"`, `"suspended"`,
    /// `"banned"`). Compared against the *effective* state — a
    /// suspended row past its expiry filters as `"active"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_state: Option<String>,
}

/// Body for [`ActeonClient::set_bus_agent_admin_state`]. The
/// `expires_at` field is honored only for `admin_state = "suspended"`;
/// the server returns 400 if it is set alongside another state.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SetBusAgentAdminState {
    /// Target state. One of `"active"`, `"suspended"`, `"banned"`.
    pub admin_state: String,
    /// Operator-supplied reason. Surfaced to the agent owner on the
    /// 403 returned by a blocked `send_to_bus_agent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional RFC-3339 expiry (only honored for `suspended`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusAgentHeartbeat {
    pub agent_id: String,
    pub last_heartbeat_at: String,
    pub status: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SendToBusAgent {
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusAgentSendReceipt {
    pub inbox_topic: String,
    pub agent_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: String,
}

// ----- Phase 5: conversation DTOs -----

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RegisterBusConversation {
    pub conversation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participants: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events_topic: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

/// `events_topic` is intentionally absent — once a conversation is
/// registered, the topic it produces to is fixed. Migrating mid-thread
/// would split the message log across two topics; delete and
/// re-register if you need a different topic.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UpdateBusConversation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participants: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusConversationState {
    Active,
    Resolved,
    Archived,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusConversationTransition {
    Resolve,
    Reopen,
    Archive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusConversation {
    pub conversation_id: String,
    pub namespace: String,
    pub tenant: String,
    #[serde(default)]
    pub title: Option<String>,
    pub state: BusConversationState,
    #[serde(default)]
    pub participants: Vec<String>,
    pub events_topic: String,
    #[serde(default)]
    pub labels: HashMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListBusConversationsResponse {
    pub conversations: Vec<BusConversation>,
    pub count: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct BusConversationFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AppendBusConversationMessage {
    pub payload: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusConversationAppendReceipt {
    pub events_topic: String,
    pub conversation_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ReplayBusConversationParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Resume token from a previous response's `cursor`. When set,
    /// `from` is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusConversationReplayMessage {
    pub partition: i32,
    pub offset: i64,
    #[serde(default)]
    pub key: Option<String>,
    pub payload: serde_json::Value,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub timestamp: String,
}

/// Why the server-side replay loop terminated. `Complete` = thread
/// fully drained at scan time; `Limit` and `Timeout` = partial,
/// follow-up needed via `cursor`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusReplayExitReason {
    Complete,
    Limit,
    Timeout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusConversationReplay {
    pub conversation_id: String,
    pub events_topic: String,
    pub messages: Vec<BusConversationReplayMessage>,
    pub exit_reason: BusReplayExitReason,
    /// `Some` when the scan is incomplete. Pass back as
    /// `ReplayBusConversationParams.cursor` to continue.
    #[serde(default)]
    pub cursor: Option<String>,
}

// ----- Phase 6a: tool-envelope DTOs -----

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PostBusToolCall {
    pub call_id: String,
    pub tool: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
    /// Phase 6c: gate this tool-call behind a human-in-the-loop
    /// approval. When true, the server parks the envelope under a
    /// `BusApproval` row and responds with `202 Accepted` plus the
    /// approval id; nothing reaches Kafka until an operator
    /// approves via [`ActeonClient::approve_bus_approval`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_approval: bool,
    /// Free-form rationale for the approval request. Persisted on
    /// the row for the operator UX. Capped at 4 KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_reason: Option<String>,
    /// Override the default approval TTL (24h). Capped at 7d. Ignored
    /// when `require_approval` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusToolResultStatus {
    Ok,
    Error,
    Canceled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostBusToolResult {
    pub call_id: String,
    pub status: BusToolResultStatus,
    #[serde(default)]
    pub output: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusToolEnvelopeReceipt {
    pub events_topic: String,
    pub conversation_id: String,
    pub call_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: String,
    /// Opaque cursor pointing at this envelope's `partition`+`offset`.
    /// Pass it back as [`BusToolResultLookupParams::cursor`] so the
    /// lookup scans only messages produced strictly after this
    /// envelope (avoids the busy-cluster denial-of-service path of
    /// scanning topic history).
    pub cursor: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BusToolResultLookupParams {
    /// Required: the conversation to scan. For `reply_to`-routed
    /// flows, set this to the `reply_to` conversation. (Defaulting
    /// to the tenant's shared events topic was unsafe — a
    /// custom-events-topic conversation would have been silently
    /// scanned at the wrong place.)
    pub conversation_id: String,
    /// Resume cursor from the originating call's
    /// [`BusToolEnvelopeReceipt::cursor`]. Strongly recommended:
    /// without one the lookup defaults to scanning from the tail of
    /// the topic, which races with the result landing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// How long to wait for a matching result. Default 5000ms; max 30000ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusToolResult {
    pub call_id: String,
    pub status: BusToolResultStatus,
    #[serde(default)]
    pub output: serde_json::Value,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub correlation_id: Option<String>,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusToolResultLookup {
    pub call_id: String,
    pub events_topic: String,
    pub conversation_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: String,
    pub result: BusToolResult,
}

// ----- Phase 6b: streaming-envelope DTOs -----

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PostBusStreamChunk {
    pub stream_id: String,
    pub chunk_seq: i64,
    #[serde(default)]
    pub body: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusStreamEndStatus {
    Complete,
    Aborted,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostBusStreamEnd {
    pub stream_id: String,
    pub chunk_seq: i64,
    pub status: BusStreamEndStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
}

// ----- Phase 6c: HITL approval DTOs -----

#[derive(Debug, Clone)]
pub enum PostBusToolCallOutcome {
    /// Posted directly: tool-call landed on Kafka.
    Produced(BusToolEnvelopeReceipt),
    /// Parked under a `BusApproval` row pending a human decision.
    Parked(BusApprovalParkedReceipt),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusApprovalStatus {
    Pending,
    Approving,
    Approved,
    Rejected,
    Expired,
}

/// Why a [`BusApprovalView`] exists — an operator gate on an outbound
/// bus tool-call, or an A2A Task paused waiting on the user.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    /// An operator must approve an outbound bus tool-call before it
    /// publishes.
    OperatorApproval,
    /// An A2A Task is paused awaiting a user-supplied credential.
    UserAuth,
    /// An A2A Task is paused awaiting clarifying user input.
    UserInput,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusApprovalParkedReceipt {
    pub approval_id: String,
    pub namespace: String,
    pub tenant: String,
    pub conversation_id: String,
    pub correlation_token: String,
    pub status: BusApprovalStatus,
    pub created_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusApprovalView {
    pub approval_id: String,
    pub namespace: String,
    pub tenant: String,
    /// Why this approval exists — operator gate vs. A2A task pause.
    pub kind: PauseKind,
    /// Target conversation. `None` for task-pause approvals.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// The A2A Task this approval pauses. `None` for operator
    /// approvals.
    #[serde(default)]
    pub task_id: Option<String>,
    pub correlation_token: String,
    pub envelope_kind: String,
    pub status: BusApprovalStatus,
    #[serde(default)]
    pub reason: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default)]
    pub decided_by: Option<String>,
    #[serde(default)]
    pub decided_at: Option<String>,
    #[serde(default)]
    pub decision_note: Option<String>,
    #[serde(default)]
    pub produced_partition: Option<i32>,
    #[serde(default)]
    pub produced_offset: Option<i64>,
    #[serde(default)]
    pub produced_at: Option<String>,
    /// Validation refusal requiring repair and an explicit approve retry.
    #[serde(default)]
    pub delivery_error: Option<String>,
    #[serde(default)]
    pub envelope: serde_json::Value,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ListBusApprovalsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<BusApprovalStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListBusApprovalsResponse {
    pub approvals: Vec<BusApprovalView>,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusApprovalDecisionRequest {
    pub decided_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusApprovalDecisionResponse {
    pub approval: BusApprovalView,
    #[serde(default)]
    pub receipt: Option<BusToolEnvelopeReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusStreamEnvelopeReceipt {
    pub events_topic: String,
    pub conversation_id: String,
    pub stream_id: String,
    pub chunk_seq: i64,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: String,
    /// Opaque resume cursor encoding `{partition: offset}`. Pass it
    /// to the SSE consumer as `?cursor=` to scan from strictly after
    /// this envelope.
    pub cursor: String,
}

pub(super) async fn map_error(resp: reqwest::Response) -> Error {
    let status = resp.status().as_u16();
    let err = resp.json::<ErrorResponse>().await.ok();
    Error::Http {
        status,
        message: err.map_or_else(|| "bus API error".to_string(), |e| e.message),
    }
}
