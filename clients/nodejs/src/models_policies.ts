
// =============================================================================
// Quota Types
// =============================================================================

function quotaBehaviorToApi(value: string): unknown {
  if (value.startsWith("degrade:")) return { degrade: { fallback_provider: value.slice(8) } };
  if (value.startsWith("notify:")) return { notify: { target: value.slice(7) } };
  return value;
}

function parseQuotaBehavior(value: unknown): string {
  if (typeof value === "string") return value;
  const behavior = value as { degrade?: { fallback_provider: string }; notify?: { target: string } };
  if (behavior.degrade) return `degrade:${behavior.degrade.fallback_provider}`;
  if (behavior.notify) return `notify:${behavior.notify.target}`;
  throw new TypeError("Unsupported quota behavior");
}

function parseQuotaWindow(value: unknown): string {
  return typeof value === "string" ? value : String((value as { custom: { seconds: number } }).custom.seconds);
}

/** Request to create a quota policy.
 *
 * Omit ``provider`` (or pass ``undefined``) for a generic tenant-wide
 * policy, or set it to a provider name such as ``"slack"`` to scope
 * the policy to a single provider. Generic and per-provider
 * policies may coexist for the same ``(namespace, tenant)``.
 */
export interface CreateQuotaRequest {
  /** Omission defaults to enabled on the server. */
  enabled?: boolean;
  provider?: string;
  /** Caller-id scope. When set, only dispatches by that principal count against the policy. */
  principal?: string;
  /** When true, a separate counter is maintained per unique caller. Ignored if `principal` is set. */
  perPrincipal?: boolean;
  maxActions: number;
  window: string;
  overageBehavior: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert a CreateQuotaRequest to the API request format. */
export function createQuotaRequestToApi(req: CreateQuotaRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {max_actions: req.maxActions, window: req.window, overage_behavior: quotaBehaviorToApi(req.overageBehavior)
  };
  if (req.enabled !== undefined) result.enabled = req.enabled;
  if (req.provider !== undefined) result.provider = req.provider;
  if (req.principal !== undefined) result.principal = req.principal;
  if (req.perPrincipal !== undefined) result.per_principal = req.perPrincipal;
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** Request to update a quota policy. */
export interface UpdateQuotaRequest {
  perPrincipal?: boolean;
  labels?: Record<string, string>;
  maxActions?: number;
  window?: string;
  overageBehavior?: string;
  description?: string;
  enabled?: boolean;
}

/** Convert an UpdateQuotaRequest to the API request format. */
export function updateQuotaRequestToApi(req: UpdateQuotaRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {
  };
  if (req.maxActions !== undefined) result.max_actions = req.maxActions;
  if (req.window !== undefined) result.window = req.window;
  if (req.overageBehavior !== undefined) result.overage_behavior = quotaBehaviorToApi(req.overageBehavior);
  if (req.description !== undefined) result.description = req.description;
  if (req.enabled !== undefined) result.enabled = req.enabled;
  if (req.perPrincipal !== undefined) result.per_principal = req.perPrincipal;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** A quota policy. */
export interface QuotaPolicy {
  id: string;
  namespace: string;
  tenant: string;
  /** Provider scope (``undefined`` for generic catch-all policies). */
  provider?: string;
  /** Principal (caller-id) scope (``undefined`` to apply to every caller). */
  principal?: string;
  /** Whether this policy maintains a separate counter per caller. */
  perPrincipal: boolean;
  maxActions: number;
  window: string;
  overageBehavior: string;
  enabled: boolean;
  createdAt: string;
  updatedAt: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Parse a QuotaPolicy from API response. */
export function parseQuotaPolicy(data: Record<string, unknown>): QuotaPolicy {
  return {
    id: data.id as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    provider: data.provider as string | undefined,
    principal: data.principal as string | undefined,
    perPrincipal: (data.per_principal as boolean | undefined) ?? false,
    maxActions: data.max_actions as number,
    window: parseQuotaWindow(data.window),
    overageBehavior: parseQuotaBehavior(data.overage_behavior),
    enabled: data.enabled as boolean,
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    description: data.description as string | undefined,
    labels: data.labels as Record<string, string> | undefined,
  };
}

/** Response from listing quota policies. */
export interface ListQuotasResponse {
  quotas: QuotaPolicy[];
  count: number;
  nextCursor?: string | null;
  examined: number;
  indexMigration: boolean;
}

/** Parse a ListQuotasResponse from API response. */
export function parseListQuotasResponse(data: Record<string, unknown>): ListQuotasResponse {
  const items = data.quotas as Record<string, unknown>[];
  return {
    quotas: items.map(parseQuotaPolicy),
    count: data.count as number,
    nextCursor: data.next_cursor as string | null | undefined,
    examined: (data.examined as number | undefined) ?? 0,
    indexMigration: (data.index_migration as boolean | undefined) ?? false,
  };
}

/** Current usage statistics for a quota. */
export interface QuotaUsage {
  tenant: string;
  namespace: string;
  used: number;
  limit: number;
  remaining: number;
  window: string;
  resetsAt: string;
  overageBehavior: string;
}

/** Parse a QuotaUsage from API response. */
export function parseQuotaUsage(data: Record<string, unknown>): QuotaUsage {
  return {
    tenant: data.tenant as string,
    namespace: data.namespace as string,
    used: data.used as number,
    limit: data.limit as number,
    remaining: data.remaining as number,
    window: parseQuotaWindow(data.window),
    resetsAt: data.resets_at as string,
    overageBehavior: parseQuotaBehavior(data.overage_behavior),
  };
}

// =============================================================================
// Silence Types
// =============================================================================

/** A single label matcher inside a silence. Matchers are AND-ed. */
export interface SilenceMatcher {
  name: string;
  value: string;
  /** One of: `"equal"`, `"not_equal"`, `"regex"`, `"not_regex"`. */
  op: string;
}

/** Request to create a silence.
 *
 * Either ``endsAt`` or ``durationSeconds`` must be supplied. When
 * ``startsAt`` is omitted, the server uses its current time.
 */
export interface CreateSilenceRequest {
  matchers: SilenceMatcher[];
  comment: string;
  startsAt?: string;
  endsAt?: string;
  durationSeconds?: number;
}

/** Convert a CreateSilenceRequest to the API request format. */
export function createSilenceRequestToApi(
  req: CreateSilenceRequest
): Record<string, unknown> {
  const result: Record<string, unknown> = {matchers: req.matchers.map((m) => ({
      name: m.name,
      value: m.value,
      op: m.op,
    })), comment: req.comment
  };
  if (req.startsAt !== undefined) result.starts_at = req.startsAt;
  if (req.endsAt !== undefined) result.ends_at = req.endsAt;
  if (req.durationSeconds !== undefined)
    result.duration_seconds = req.durationSeconds;
  return result;
}

/** Request to extend a silence or edit its comment.
 *
 * Matchers are immutable — to change them, expire the silence and
 * create a new one.
 */
export interface UpdateSilenceRequest {
  endsAt?: string;
  comment?: string;
}

/** Convert an UpdateSilenceRequest to the API request format. */
export function updateSilenceRequestToApi(
  req: UpdateSilenceRequest
): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  if (req.endsAt !== undefined) result.ends_at = req.endsAt;
  if (req.comment !== undefined) result.comment = req.comment;
  return result;
}

/** A time-bounded label-pattern mute. */
export interface Silence {
  id: string;
  namespace: string;
  tenant: string;
  matchers: SilenceMatcher[];
  startsAt: string;
  endsAt: string;
  createdBy: string;
  comment: string;
  createdAt: string;
  updatedAt: string;
  /** ``true`` when the current server time is within
   * ``[startsAt, endsAt)``. */
  active: boolean;
}

/** Parse a Silence from API response. */
export function parseSilence(data: Record<string, unknown>): Silence {
  const matchers = (data.matchers as Record<string, unknown>[]).map((m) => ({
    name: m.name as string,
    value: m.value as string,
    op: (m.op as string) ?? "equal",
  }));
  return {
    id: data.id as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    matchers,
    startsAt: data.starts_at as string,
    endsAt: data.ends_at as string,
    createdBy: (data.created_by as string) ?? "",
    comment: (data.comment as string) ?? "",
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    active: (data.active as boolean) ?? false,
  };
}

/** Response from listing silences. */
export interface ListSilencesResponse {
  silences: Silence[];
  count: number;
}

/** Parse a ListSilencesResponse from API response. */
export function parseListSilencesResponse(
  data: Record<string, unknown>
): ListSilencesResponse {
  const items = (data.silences as Record<string, unknown>[]) ?? [];
  return {
    silences: items.map(parseSilence),
    count: data.count as number,
  };
}

// =============================================================================
// Time Interval Types
// =============================================================================

/** Time-of-day window in `HH:MM` (24-hour clock). */
export interface TimeOfDayInput {
  start: string;
  end: string;
}

/** Inclusive integer range used for weekdays/days_of_month/months/years. */
export interface NumericRange {
  start: number;
  end: number;
}

/** One TimeRange entry inside a TimeInterval. Empty fields = "any". */
export interface TimeRange {
  times?: TimeOfDayInput[];
  weekdays?: NumericRange[];
  daysOfMonth?: NumericRange[];
  months?: NumericRange[];
  years?: NumericRange[];
}

function timeRangeToApi(r: TimeRange): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (r.times && r.times.length) out.times = r.times;
  if (r.weekdays && r.weekdays.length) out.weekdays = r.weekdays;
  if (r.daysOfMonth && r.daysOfMonth.length) out.days_of_month = r.daysOfMonth;
  if (r.months && r.months.length) out.months = r.months;
  if (r.years && r.years.length) out.years = r.years;
  return out;
}

function timeRangeFromApi(data: Record<string, unknown>): TimeRange {
  return {
    times: (data.times as TimeOfDayInput[]) ?? [],
    weekdays: (data.weekdays as NumericRange[]) ?? [],
    daysOfMonth: (data.days_of_month as NumericRange[]) ?? [],
    months: (data.months as NumericRange[]) ?? [],
    years: (data.years as NumericRange[]) ?? [],
  };
}

export interface CreateTimeIntervalRequest {
  name: string;
  timeRanges: TimeRange[];
  location?: string;
  description?: string;
}

export function createTimeIntervalRequestToApi(
  req: CreateTimeIntervalRequest
): Record<string, unknown> {
  const out: Record<string, unknown> = {name: req.name, time_ranges: req.timeRanges.map(timeRangeToApi)
  };
  if (req.location !== undefined) out.location = req.location;
  if (req.description !== undefined) out.description = req.description;
  return out;
}

export interface UpdateTimeIntervalRequest {
  timeRanges?: TimeRange[];
  location?: string;
  description?: string;
}

export function updateTimeIntervalRequestToApi(
  req: UpdateTimeIntervalRequest
): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (req.timeRanges !== undefined)
    out.time_ranges = req.timeRanges.map(timeRangeToApi);
  if (req.location !== undefined) out.location = req.location;
  if (req.description !== undefined) out.description = req.description;
  return out;
}

export interface TimeInterval {
  name: string;
  namespace: string;
  tenant: string;
  timeRanges: TimeRange[];
  location?: string;
  description?: string;
  createdBy: string;
  createdAt: string;
  updatedAt: string;
  matchesNow: boolean;
}

export function parseTimeInterval(
  data: Record<string, unknown>
): TimeInterval {
  return {
    name: data.name as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    timeRanges: ((data.time_ranges as Record<string, unknown>[]) ?? []).map(
      timeRangeFromApi
    ),
    location: data.location as string | undefined,
    description: data.description as string | undefined,
    createdBy: (data.created_by as string) ?? "",
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    matchesNow: (data.matches_now as boolean) ?? false,
  };
}

export interface ListTimeIntervalsResponse {
  timeIntervals: TimeInterval[];
  count: number;
}

export function parseListTimeIntervalsResponse(
  data: Record<string, unknown>
): ListTimeIntervalsResponse {
  const items = (data.time_intervals as Record<string, unknown>[]) ?? [];
  return {
    timeIntervals: items.map(parseTimeInterval),
    count: (data.count as number) ?? 0,
  };
}

// =============================================================================
// Retention Policy Types
// =============================================================================

/** Request to create a retention policy. */
export interface CreateRetentionRequest {
  auditTtlSeconds: number;
  stateTtlSeconds: number;
  eventTtlSeconds: number;
  timelineTtlSeconds?: number;
  cdcLedgerTtlSeconds?: number;
  cdcArchiveTtlSeconds?: number;
  complianceHold?: boolean;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert a CreateRetentionRequest to the API request format. */
export function createRetentionRequestToApi(req: CreateRetentionRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {audit_ttl_seconds: req.auditTtlSeconds, state_ttl_seconds: req.stateTtlSeconds, event_ttl_seconds: req.eventTtlSeconds, timeline_ttl_seconds: req.timelineTtlSeconds, cdc_ledger_ttl_seconds: req.cdcLedgerTtlSeconds, cdc_archive_ttl_seconds: req.cdcArchiveTtlSeconds
  };
  if (req.complianceHold !== undefined) result.compliance_hold = req.complianceHold;
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** Request to update a retention policy. */
export interface UpdateRetentionRequest {
  enabled?: boolean;
  auditTtlSeconds?: number;
  stateTtlSeconds?: number;
  eventTtlSeconds?: number;
  timelineTtlSeconds?: number;
  cdcLedgerTtlSeconds?: number;
  cdcArchiveTtlSeconds?: number;
  complianceHold?: boolean;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert an UpdateRetentionRequest to the API request format. */
export function updateRetentionRequestToApi(req: UpdateRetentionRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  if (req.enabled !== undefined) result.enabled = req.enabled;
  if (req.auditTtlSeconds !== undefined) result.audit_ttl_seconds = req.auditTtlSeconds;
  if (req.stateTtlSeconds !== undefined) result.state_ttl_seconds = req.stateTtlSeconds;
  if (req.eventTtlSeconds !== undefined) result.event_ttl_seconds = req.eventTtlSeconds;
  if (req.timelineTtlSeconds !== undefined) result.timeline_ttl_seconds = req.timelineTtlSeconds;
  if (req.cdcLedgerTtlSeconds !== undefined) result.cdc_ledger_ttl_seconds = req.cdcLedgerTtlSeconds;
  if (req.cdcArchiveTtlSeconds !== undefined) result.cdc_archive_ttl_seconds = req.cdcArchiveTtlSeconds;
  if (req.complianceHold !== undefined) result.compliance_hold = req.complianceHold;
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** A retention policy. */
export interface RetentionPolicy {
  id: string;
  namespace: string;
  tenant: string;
  enabled: boolean;
  auditTtlSeconds?: number;
  stateTtlSeconds?: number;
  eventTtlSeconds?: number;
  timelineTtlSeconds?: number | null;
  cdcLedgerTtlSeconds?: number | null;
  cdcArchiveTtlSeconds?: number | null;
  complianceHold: boolean;
  createdAt: string;
  updatedAt: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Parse a RetentionPolicy from API response. */
export function parseRetentionPolicy(data: Record<string, unknown>): RetentionPolicy {
  return {
    id: data.id as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    enabled: data.enabled as boolean,
    auditTtlSeconds: data.audit_ttl_seconds as number | undefined,
    stateTtlSeconds: data.state_ttl_seconds as number | undefined,
    eventTtlSeconds: data.event_ttl_seconds as number | undefined,
    timelineTtlSeconds: data.timeline_ttl_seconds as number | null | undefined,
    cdcLedgerTtlSeconds: data.cdc_ledger_ttl_seconds as number | null | undefined,
    cdcArchiveTtlSeconds: data.cdc_archive_ttl_seconds as number | null | undefined,
    complianceHold: data.compliance_hold as boolean,
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    description: data.description as string | undefined,
    labels: data.labels as Record<string, string> | undefined,
  };
}

/** Response from listing retention policies. */
export interface ListRetentionResponse {
  policies: RetentionPolicy[];
  count: number;
  nextCursor?: string | null;
  examined: number;
  indexMigration: boolean;
}

/** Parse a ListRetentionResponse from API response. */
export function parseListRetentionResponse(data: Record<string, unknown>): ListRetentionResponse {
  const items = data.policies as Record<string, unknown>[];
  return {
    policies: items.map(parseRetentionPolicy),
    count: data.count as number,
    nextCursor: data.next_cursor as string | null | undefined,
    examined: (data.examined as number | undefined) ?? 0,
    indexMigration: (data.index_migration as boolean | undefined) ?? false,
  };
}
