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

