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

