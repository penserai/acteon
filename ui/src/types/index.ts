// ---- Metrics ----
export interface MetricsResponse {
  dispatched: number
  executed: number
  deduplicated: number
  suppressed: number
  silenced?: number
  muted?: number
  rerouted: number
  throttled: number
  failed: number
  pending_approval?: number
  chains_started: number
  chains_completed: number
  chains_failed: number
  chains_cancelled: number
  circuit_open?: number
  circuit_transitions?: number
  circuit_fallbacks?: number
  scheduled?: number
  llm_guardrail_allowed?: number
  llm_guardrail_denied?: number
  llm_guardrail_errors?: number
  recurring_dispatched?: number
  recurring_events_emitted?: number
  recurring_errors?: number
  recurring_skipped?: number
  recurring_active?: number
  quota_exceeded?: number
  quota_warned?: number
  quota_degraded?: number
  quota_notified?: number
  retention_deleted_state?: number
  retention_skipped_compliance?: number
  retention_errors?: number
  wasm_invocations?: number
  wasm_errors?: number
  // Action signing observability. All optional for backward compat
  // with older servers that haven't shipped the signing observability
  // PR yet.
  signing_verified?: number
  signing_invalid?: number
  signing_unknown_signer?: number
  signing_scope_denied?: number
  signing_unsigned_rejected?: number
  signing_unsigned_allowed?: number
  // Replay protection is independent of signing — this counter
  // increments whether or not a valid signature was presented.
  replay_rejected?: number
  // `true` when the server has `[signing]` configured, even if no
  // signed traffic has flowed yet. Lets the dashboard show the
  // signing cards on day zero instead of waiting for the first event.
  signing_enabled?: boolean
  embedding?: EmbeddingMetrics
}

export interface EmbeddingMetrics {
  similarity_requests: number
  similarity_errors: number
  topic_cache_hits: number
  topic_cache_misses: number
  text_cache_hits: number
  text_cache_misses: number
}

export interface HealthResponse {
  status: string
  metrics: MetricsResponse
}

// ---- Attachments ----
export interface Attachment {
  id: string
  name: string
  filename: string
  content_type: string
  data_base64: string
}

// ---- Dispatch ----
export interface DispatchRequest {
  provider: string
  action_type: string
  payload: Record<string, unknown>
  metadata?: Record<string, string>
  dedup_key?: string
  fingerprint?: string
  status?: string
  starts_at?: string
  ends_at?: string
  attachments?: Attachment[]
}

export interface DispatchResponse {
  action_id: string
  outcome: string
  details: Record<string, unknown> | null
}

// ---- Rules ----
export interface RuleSummary {
  name: string
  priority: number
  description?: string
  enabled: boolean
}

// ---- Audit ----
export interface AuditRecord {
  id: string
  action_id: string
  chain_id?: string
  namespace: string
  tenant: string
  provider: string
  action_type: string
  verdict: string
  matched_rule?: string
  outcome: string
  action_payload?: Record<string, unknown>
  verdict_details: Record<string, unknown>
  outcome_details: Record<string, unknown>
  metadata: Record<string, string>
  dispatched_at: string
  completed_at: string
  duration_ms: number
  expires_at?: string
  caller_id: string
  auth_method: string
  record_hash?: string
  previous_hash?: string
  sequence_number?: number
  attachment_metadata?: Record<string, unknown>[]
  // Action signing fields — present only when the action was signed.
  signature?: string
  signer_id?: string
  kid?: string
  canonical_hash?: string
}

export interface AuditPage {
  records: AuditRecord[]
  /**
   * Total matching records, when the backend computed it. Cursor
   * pagination skips the count, so this is `undefined` after the first
   * cursor-driven request.
   */
  total?: number
  limit: number
  offset: number
  /**
   * Opaque cursor pointing at the next page, or `undefined` when this
   * page is the last. Pass into `AuditQuery.cursor` to resume.
   */
  next_cursor?: string
}

export interface AuditQuery {
  provider?: string
  action_type?: string
  outcome?: string
  verdict?: string
  matched_rule?: string
  caller_id?: string
  chain_id?: string
  /**
   * Filter by the `signer_id` stamped on signed actions. Unsigned
   * records never match.
   */
  signer_id?: string
  /**
   * Filter by the key identifier (`kid`) stamped on signed actions.
   * Combine with `signer_id` to narrow to a specific `(signer, key)`
   * pair across a rotation window.
   */
  kid?: string
  from?: string
  to?: string
  limit?: number
  /**
   * Legacy offset pagination — prefer `cursor` for deep pagination.
   * Large offsets degrade linearly on every backend.
   */
  offset?: number
  /** Opaque pagination cursor returned by the previous page. */
  cursor?: string
}

export interface ReplayResult {
  original_action_id: string
  new_action_id: string
  success: boolean
  error?: string
}

export interface ReplaySummary {
  replayed: number
  failed: number
  skipped: number
  results: ReplayResult[]
}

// ---- Chains ----
export interface ChainSummary {
  chain_id: string
  chain_name: string
  status: string
  current_step: number
  total_steps: number
  started_at: string
  updated_at: string
}

export interface ChainStepStatus {
  name: string
  provider: string
  status: string
  response_body?: Record<string, unknown>
  error?: string
  completed_at?: string
  sub_chain?: string
  child_chain_id?: string
  parallel_sub_steps?: ChainStepStatus[]
  attempt?: number
  max_retries?: number
}

export interface ChainDetailResponse {
  wait_state?: ExecutionWaitState
  chain_id: string
  namespace: string
  tenant: string
  chain_name: string
  status: string
  current_step: number
  total_steps: number
  steps: ChainStepStatus[]
  started_at: string
  updated_at: string
  expires_at?: string
  cancel_reason?: string
  cancelled_by?: string
  execution_path: string[]
  parent_chain_id?: string
  child_chain_ids?: string[]
}

export interface BranchCondition {
  field: string
  operator: 'Eq' | 'Neq' | 'Contains' | 'Exists'
  value?: unknown
  target: string
}

export interface ParallelSubStepConfig {
  name: string
  provider: string
  action_type: string
  payload_template: Record<string, unknown>
  on_failure?: string
  branches: BranchCondition[]
}

export interface ParallelStepGroup {
  steps: ParallelSubStepConfig[]
  join: string
  on_failure: string
  timeout_seconds?: number
  max_concurrency?: number
}

export interface ChainStepConfig {
  name: string
  provider: string
  action_type: string
  payload_template: Record<string, unknown>
  on_failure?: string
  delay_seconds?: number
  branches: BranchCondition[]
  default_next?: string
  sub_chain?: string
  parallel?: ParallelStepGroup
}

export interface StepAttemptResponse {
  attempt: number
  started_at: string
  completed_at: string
  success: boolean
  duration_ms: number
  error: string | null
}

export interface StepHistoryEntry {
  name: string
  step_index: number
  current_attempt: number
  max_retries: number | null
  attempts: StepAttemptResponse[]
}

export interface ChainHistoryResponse {
  chain_id: string
  chain_name: string
  status: string
  steps: StepHistoryEntry[]
}

// ---- Execution event history ----
export interface ExecutionHistoryEvent {
  event_id: number
  timestamp: string
  event_type: string
  // Event-specific fields (step_name, signal_name, fire_at, error, ...).
  [key: string]: unknown
}

export interface ExecutionHistoryResponse {
  execution_id: string
  events: ExecutionHistoryEvent[]
  next_cursor?: string
}

// ---- Chain Definitions ----
export interface ChainDefinitionSummary {
  name: string
  steps_count: number
  has_branches: boolean
  has_parallel: boolean
  has_sub_chains: boolean
  on_failure: string
  timeout_seconds?: number
}

export interface ChainDefinitionListResponse {
  definitions: ChainDefinitionSummary[]
}

export interface ChainDefinition {
  name: string
  steps: ChainStepConfig[]
  on_failure: string
  timeout_seconds?: number
  on_cancel?: { provider: string; action_type: string }
}

// ---- Chain DAG ----
export interface DagNode {
  name: string
  node_type: 'step' | 'sub_chain' | 'parallel' | 'timer' | 'wait_for_signal' | 'worker'
  provider?: string
  action_type?: string
  sub_chain_name?: string
  status?: string
  child_chain_id?: string
  children?: DagResponse
  parallel_children?: DagNode[]
  parallel_join?: string
  attempt?: number
  max_retries?: number
}

export interface DagEdge {
  source: string
  target: string
  label?: string
  on_execution_path: boolean
}

export interface DagResponse {
  chain_name: string
  chain_id?: string
  status?: string
  nodes: DagNode[]
  edges: DagEdge[]
  execution_path: string[]
}

// ---- Approvals ----
export interface ApprovalStatus {
  token: string
  status: string
  rule: string
  message?: string
  created_at: string
  expires_at: string
  decided_at?: string
}

// ---- Circuit Breakers ----
export interface CircuitBreakerStatus {
  provider: string
  state: 'closed' | 'open' | 'half_open'
  failure_threshold: number
  success_threshold: number
  recovery_timeout_seconds: number
  fallback_provider?: string
}

// ---- Provider Health ----
export interface ProviderHealthStatus {
  provider: string
  healthy: boolean
  health_check_error?: string
  health_checked_at?: number
  health_cache_ttl_ms?: number
  circuit_breaker_state?: string
  total_requests: number
  successes: number
  failures: number
  success_rate: number
  avg_latency_ms: number
  p50_latency_ms: number
  p95_latency_ms: number
  p99_latency_ms: number
  last_request_at?: number
  last_error?: string
}

// ---- DLQ ----
export interface DlqStats {
  enabled: boolean
  count: number
  recoverable: boolean
  count_is_exact: boolean
}
export interface DlqRecord {
  id: string; action_id: string; namespace: string; tenant: string
  provider: string; action_type: string; error: string; attempts: number; timestamp: number
  status: 'available' | 'claimed' | 'replaying' | 'replayed' | 'acknowledged' | 'discarded'
  failed_provider: string | null; claim_owner: string | null; attempt_id: string | null
  claim_expires_at: number | null; replay_started_at: number | null; completed_at: number | null
  resolved_by: string | null; resolution: string | null
  payload_unavailable: boolean; receipt_unavailable: boolean
  action?: Record<string, unknown>
  replay_outcome?: { http_status: number; body: unknown }
}
export interface DlqPage { entries: DlqRecord[]; next_cursor: string | null; examined: number }
export interface DlqClaim { entry: DlqRecord; claim_token: string; expires_at: number }

// ---- Events ----
export interface EventState {
  fingerprint: string
  state: string
  action_type?: string
  updated_at?: string
}

// ---- Groups ----
export interface EventGroup {
  group_id: string
  group_key: string
  event_count: number
  state: string
  notify_at: string
  created_at: string
}

// ---- Silences ----
export type SilenceMatchOp = 'equal' | 'not_equal' | 'regex' | 'not_regex'

export interface SilenceMatcher {
  name: string
  value: string
  op: SilenceMatchOp
}

export interface Silence {
  id: string
  namespace: string
  tenant: string
  matchers: SilenceMatcher[]
  starts_at: string
  ends_at: string
  created_by: string
  comment: string
  created_at: string
  updated_at: string
  active: boolean
}

export interface CreateSilenceRequest {
  matchers: SilenceMatcher[]
  starts_at?: string
  ends_at?: string
  duration_seconds?: number
  comment: string
}

export interface UpdateSilenceRequest {
  ends_at?: string
  comment?: string
}

// ---- Time Intervals ----
export interface TimeOfDayInput {
  start: string
  end: string
}

export interface NumericRange {
  start: number
  end: number
}

export interface TimeRange {
  times?: TimeOfDayInput[]
  weekdays?: NumericRange[]
  days_of_month?: NumericRange[]
  months?: NumericRange[]
  years?: NumericRange[]
}

export interface TimeInterval {
  name: string
  namespace: string
  tenant: string
  time_ranges: TimeRange[]
  location?: string
  description?: string
  created_by: string
  created_at: string
  updated_at: string
  matches_now: boolean
}

export interface CreateTimeIntervalRequest {
  name: string
  time_ranges: TimeRange[]
  location?: string
  description?: string
}

export interface UpdateTimeIntervalRequest {
  time_ranges?: TimeRange[]
  location?: string
  description?: string
}

// ---- Stream ----
export interface StreamEvent {
  id: string
  timestamp: string
  event_type: string
  namespace: string
  tenant: string
  action_type: string
  action_id: string
}

// ---- Auth ----
export interface LoginRequest {
  username: string
  password: string
}

export interface LoginResponse {
  token: string
}

// ---- Similarity ----
export interface SimilarityRequest {
  text: string
  topic: string
}

export interface SimilarityResponse {
  similarity: number
  topic: string
}

// ---- Recurring Actions ----

/** Summary returned in list responses. */
export interface RecurringActionSummary {
  id: string
  namespace: string
  tenant: string
  cron_expr: string
  timezone: string
  enabled: boolean
  provider: string
  action_type: string
  next_execution_at: string | null
  execution_count: number
  description: string | null
  created_at: string
}

/** Full detail returned by GET /v1/recurring/:id. */
export interface RecurringAction extends RecurringActionSummary {
  payload: Record<string, unknown>
  metadata: Record<string, string>
  dedup_key: string | null
  last_executed_at: string | null
  ends_at: string | null
  max_executions: number | null
  labels: Record<string, string>
  updated_at: string
}

export interface RecurringActionListResponse {
  recurring_actions: RecurringActionSummary[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export interface CreateRecurringActionRequest {
  cron_expression: string
  timezone: string
  provider: string
  action_type: string
  payload: Record<string, unknown>
  metadata?: Record<string, string>
  dedup_key?: string | null
  description?: string | null
  ends_at?: string | null
  max_executions?: number | null
  enabled?: boolean
}

export interface CreateRecurringActionResponse {
  id: string
  name: string | null
  next_execution_at: string | null
  status: string
}

export interface UpdateRecurringActionRequest {
  name?: string | null
  cron_expression?: string
  timezone?: string
  enabled?: boolean
  provider?: string
  action_type?: string
  payload?: Record<string, unknown>
  metadata?: Record<string, string>
  dedup_key?: string | null
  description?: string | null
  max_executions?: number | null
  ends_at?: string | null
}

export interface PauseResumeResponse {
  id: string
  enabled: boolean
  next_execution_at: string | null
}

// ---- Rule Playground ----

export interface EvaluateRulesRequest {
  provider: string
  action_type: string
  payload: Record<string, unknown>
  metadata?: Record<string, string>
  include_disabled?: boolean
  evaluate_all?: boolean
  evaluate_at?: string | null
  mock_state?: Record<string, string>
}

export interface SemanticMatchDetail {
  extracted_text: string
  topic: string
  similarity: number
  threshold: number
}

export interface RuleTraceEntry {
  rule_name: string
  priority: number
  enabled: boolean
  condition_display: string
  result: 'matched' | 'not_matched' | 'skipped' | 'error'
  evaluation_duration_us: number
  action: string
  source: string
  description?: string
  skip_reason?: string
  error?: string
  semantic_details?: SemanticMatchDetail
  modify_patch?: Record<string, unknown>
  modified_payload_preview?: Record<string, unknown>
  wasm_details?: WasmTraceDetails
}

export interface WasmTraceDetails {
  plugin: string
  function: string
  verdict: boolean
  message?: string
  duration_us: number
  memory_used_bytes?: number
}

export interface EvaluateRulesResponse {
  verdict: string
  matched_rule?: string
  has_errors: boolean
  total_rules_evaluated: number
  total_rules_skipped: number
  evaluation_duration_us: number
  trace: RuleTraceEntry[]
  context: {
    time: Record<string, unknown>
    environment_keys: string[]
    accessed_state_keys?: string[]
    effective_timezone?: string
  }
  modified_payload?: Record<string, unknown>
}

// ---- WASM Plugins ----

export interface WasmPlugin {
  name: string
  description: string | null
  enabled: boolean
  memory_limit_bytes: number
  timeout_ms: number
  invocation_count: number
  last_invoked_at: string | null
  registered_at: string
}

export interface WasmPluginListResponse {
  plugins: WasmPlugin[]
  total: number
}

export interface WasmTestRequest {
  function: string
  input: Record<string, unknown>
}

export interface WasmTestResponse {
  verdict: boolean
  message: string | null
  metadata: Record<string, unknown> | null
  duration_us: number
}

// ---- Config ----
export interface ConfigResponse {
  execution_authority_enabled?: boolean
  server: {
    host: string
    port: number
    shutdown_timeout_seconds: number
    external_url: string | null
    max_sse_connections_per_tenant: number | null
  }
  state: {
    backend: string
    has_url: boolean
    prefix: string | null
    region: string | null
    table_name: string | null
  }
  executor: {
    max_retries: number | null
    timeout_seconds: number | null
    max_concurrent: number | null
    dlq_enabled: boolean
  }
  rules: {
    directory: string | null
    default_timezone: string | null
  }
  audit: {
    enabled: boolean
    backend: string
    has_url: boolean
    prefix: string
    ttl_seconds: number | null
    cleanup_interval_seconds: number
    store_payload: boolean
    redact: { enabled: boolean; field_count: number; placeholder: string }
  }
  auth: {
    enabled: boolean
    config_path: string | null
    watch: boolean | null
    authority?: {
      namespace: string
      tenant: string
      source_id: string
      bootstrap: boolean
    } | null
  }
  rate_limit: {
    enabled: boolean
    config_path: string | null
    on_error: string
  }
  llm_guardrail: {
    enabled: boolean
    endpoint: string
    model: string
    has_api_key: boolean
    policy: string
    policy_keys: string[]
    fail_open: boolean
    timeout_seconds: number | null
    temperature: number | null
    max_tokens: number | null
  }
  embedding: {
    enabled: boolean
    endpoint: string
    model: string
    has_api_key: boolean
    timeout_seconds: number
    fail_open: boolean
    topic_cache_capacity: number
    topic_cache_ttl_seconds: number
    text_cache_capacity: number
    text_cache_ttl_seconds: number
  }
  circuit_breaker: {
    enabled: boolean
    failure_threshold: number
    success_threshold: number
    recovery_timeout_seconds: number
    provider_overrides: string[]
  }
  background: {
    enabled: boolean
    enable_group_flush: boolean
    enable_timeout_processing: boolean
    enable_approval_retry: boolean
    enable_scheduled_actions: boolean
    enable_recurring_actions: boolean
    enable_retention_reaper: boolean
    enable_template_sync: boolean
    group_flush_interval_seconds: number
    timeout_check_interval_seconds: number
    cleanup_interval_seconds: number
    scheduled_check_interval_seconds: number
    recurring_check_interval_seconds: number
    retention_check_interval_seconds: number
    template_sync_interval_seconds: number
    max_recurring_actions_per_tenant: number
  }
  telemetry: {
    enabled: boolean
    endpoint: string
    service_name: string
    sample_ratio: number
    protocol: string
    timeout_seconds: number
    resource_attribute_keys: string[]
  }
  chains: {
    max_concurrent_advances: number
    completed_chain_ttl_seconds: number
    definitions: Array<{ name: string; steps_count: number; timeout_seconds: number | null }>
  }
  providers: Array<{ name: string; provider_type: string; url: string | null; header_count: number; has_token?: boolean; has_auth_token?: boolean; has_webhook_url?: boolean; email_backend?: string; aws_region?: string }>
  ui: { enabled: boolean; dist_path: string }
  encryption: { enabled: boolean }
  wasm: { enabled: boolean; plugin_dir: string | null; default_memory_limit_bytes: number; default_timeout_ms: number }
  compliance: { mode: string; immutable_audit: boolean; hash_chain: boolean; sync_audit_writes: boolean }
  attachments: { max_attachments_per_action: number; max_inline_bytes: number }
}

// ---- Quotas ----

export type QuotaWindow = 'hourly' | 'daily' | 'weekly' | 'monthly' | { custom: { seconds: number } }
export type OverageBehavior = 'block' | 'warn' | { degrade: { fallback_provider: string } } | { notify: { target: string } }

export interface QuotaPolicy {
  id: string
  namespace: string
  tenant: string
  provider?: string | null
  principal?: string | null
  per_principal?: boolean
  max_actions: number
  window: QuotaWindow
  overage_behavior: OverageBehavior
  enabled: boolean
  description: string | null
  labels: Record<string, string>
  created_at: string
  updated_at: string
}

export interface QuotaUsage {
  tenant: string
  namespace: string
  used: number
  limit: number
  remaining: number
  window: QuotaWindow
  resets_at: string
  overage_behavior: OverageBehavior
}

export interface QuotaListResponse {
  quotas: QuotaPolicy[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export interface CreateQuotaRequest {
  provider?: string | null
  principal?: string | null
  per_principal?: boolean
  max_actions: number
  window: string
  overage_behavior: OverageBehavior
  enabled?: boolean
  description?: string | null
  labels?: Record<string, string>
}

export interface UpdateQuotaRequest {
  per_principal?: boolean
  max_actions?: number
  window?: string
  overage_behavior?: OverageBehavior
  enabled?: boolean
  description?: string | null
  labels?: Record<string, string>
}

export interface CreateQuotaResponse {
  id: string
}

// ---- Retention Policies ----

export interface RetentionPolicy {
  id: string
  namespace: string
  tenant: string
  enabled: boolean
  audit_ttl_seconds: number | null
  state_ttl_seconds: number | null
  event_ttl_seconds: number | null
  timeline_ttl_seconds?: number | null
  cdc_ledger_ttl_seconds?: number | null
  cdc_archive_ttl_seconds?: number | null
  compliance_hold: boolean
  created_at: string
  updated_at: string
  description: string | null
  labels: Record<string, string>
}

export interface RetentionListResponse {
  policies: RetentionPolicy[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export interface CreateRetentionRequest {
  audit_ttl_seconds?: number | null
  state_ttl_seconds?: number | null
  event_ttl_seconds?: number | null
  timeline_ttl_seconds?: number | null
  cdc_ledger_ttl_seconds?: number | null
  cdc_archive_ttl_seconds?: number | null
  compliance_hold?: boolean
  enabled?: boolean
  description?: string | null
  labels?: Record<string, string>
}

export interface UpdateRetentionRequest {
  audit_ttl_seconds?: number | null
  state_ttl_seconds?: number | null
  event_ttl_seconds?: number | null
  timeline_ttl_seconds?: number | null
  cdc_ledger_ttl_seconds?: number | null
  cdc_archive_ttl_seconds?: number | null
  compliance_hold?: boolean
  enabled?: boolean
  description?: string | null
  labels?: Record<string, string>
}

export interface CreateRetentionResponse {
  id: string
}

// ---- Payload Templates ----

/**
 * A profile field is either an inline string value or a $ref pointing to
 * another template by name.
 */
export type TemplateProfileField = string | { $ref: string }

export interface Template {
  id: string
  name: string
  namespace: string
  tenant: string
  content: string
  description: string | null
  created_at: string
  updated_at: string
  labels: Record<string, string>
}

export interface TemplateProfile {
  id: string
  name: string
  namespace: string
  tenant: string
  fields: Record<string, TemplateProfileField>
  description: string | null
  created_at: string
  updated_at: string
  labels: Record<string, string>
}

export interface TemplateListResponse {
  templates: Template[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export interface TemplateProfileListResponse {
  profiles: TemplateProfile[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export interface CreateTemplateRequest {
  name: string
  content: string
  description?: string | null
  labels?: Record<string, string>
}

export interface UpdateTemplateRequest {
  content?: string
  description?: string | null
  labels?: Record<string, string>
}

export interface CreateTemplateResponse {
  id: string
}

export interface CreateProfileRequest {
  name: string
  fields: Record<string, TemplateProfileField>
  description?: string | null
  labels?: Record<string, string>
}

export interface UpdateProfileRequest {
  fields?: Record<string, TemplateProfileField>
  description?: string | null
  labels?: Record<string, string>
}

export interface CreateProfileResponse {
  id: string
}

export interface RenderPreviewRequest {
  profile: string
  payload: Record<string, unknown>
}

export interface RenderPreviewResponse {
  rendered: Record<string, string>
}

// ---- Compliance ----

export type ComplianceMode = 'none' | 'soc2' | 'hipaa'

export interface ComplianceStatus {
  mode: ComplianceMode
  sync_audit_writes: boolean
  immutable_audit: boolean
  hash_chain: boolean
}

export interface HashChainVerification {
  valid: boolean
  records_checked: number
  first_broken_at: string | null
  first_record_id: string | null
  last_record_id: string | null
}

// ---- Analytics ----

export type AnalyticsMetric = 'volume' | 'outcome_breakdown' | 'top_action_types' | 'latency' | 'error_rate';
export type AnalyticsInterval = 'hourly' | 'daily' | 'weekly' | 'monthly';

export interface AnalyticsQuery {
  metric: AnalyticsMetric;
  provider?: string;
  action_type?: string;
  outcome?: string;
  interval?: AnalyticsInterval;
  from?: string;
  to?: string;
  group_by?: string;
  top_n?: number;
}

export interface AnalyticsBucket {
  timestamp: string;
  count: number;
  group?: string;
  avg_duration_ms?: number;
  p50_duration_ms?: number;
  p95_duration_ms?: number;
  p99_duration_ms?: number;
  error_rate?: number;
}

export interface AnalyticsTopEntry {
  label: string;
  count: number;
  percentage: number;
}

export interface AnalyticsResponse {
  metric: AnalyticsMetric;
  interval: AnalyticsInterval;
  from: string;
  to: string;
  buckets: AnalyticsBucket[];
  top_entries: AnalyticsTopEntry[];
  total_count: number;
}

// ---- Executions visibility ----

export interface ExecutionWaitState {
  kind: 'timer' | 'signal' | 'worker' | 'provider'
  // Kind-specific fields (step_index, fire_at, signal_name, task_id, queue,
  // timeout_at, ...).
  [key: string]: unknown
}

export interface ExecutionSummary {
  execution_id: string
  chain_name: string
  version: number
  status: string
  current_step: number
  total_steps: number
  started_at: string
  updated_at: string
  search_attributes: Record<string, unknown>
  wait_state?: ExecutionWaitState
  parent_execution_id?: string
}

export interface ListExecutionsResponse {
  executions: ExecutionSummary[]
  next_cursor?: string
}

// ---- Workflows ----

export interface WorkflowCheckpoint {
  seq: number
  name: string
  data: unknown
  recorded_at: string
}

export interface WorkflowExecutionSummary {
  execution_id: string
  workflow: string
  queue: string
  status: string
  input: unknown
  result?: unknown
  error?: string
  checkpoints: WorkflowCheckpoint[]
  awaiting?: Record<string, unknown>
  parent_id?: string
  children?: string[]
  search_attributes: Record<string, unknown>
  created_at: string
  updated_at: string
}

export interface ListWorkflowExecutionsResponse {
  executions: WorkflowExecutionSummary[]
  next_cursor?: string
}

export interface PrincipalIdentity {
  id: string
  kind: 'human' | 'agent' | 'service' | 'system'
}
export interface CredentialIdentity {
  scope: { namespace: string; tenant: string }
  credential_id: string
  authority_id?: string | null
  auth_method: string
  role: string
  principal: PrincipalIdentity | null
}

export interface PermitReference {
  id: string
  accepted_revision: number
}

export type * from "./governance"

export type * from "./workforce"
