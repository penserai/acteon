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

