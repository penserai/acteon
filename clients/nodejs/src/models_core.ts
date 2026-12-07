/**
 * Data models for the Acteon client.
 */

import { randomUUID } from "crypto";

/**
 * An attachment with explicit metadata and base64-encoded data.
 */
export interface Attachment {
  /** User-set identifier for referencing in chains. */
  id: string;
  /** Human-readable display name. */
  name: string;
  /** Filename with extension. */
  filename: string;
  /** MIME content type (e.g., "application/pdf"). */
  contentType: string;
  /** Base64-encoded file content. */
  dataBase64: string;
}

/**
 * An action to be dispatched through Acteon.
 */
export interface Action {
  /** Unique action identifier. */
  id: string;
  /** Target provider name (e.g., "email", "sms"). */
  provider: string;
  /** Type of action (e.g., "send_notification"). */
  actionType: string;
  /** Action-specific data. */
  payload: Record<string, unknown>;
  /** Optional deduplication key. */
  dedupKey?: string;
  /** Optional key-value metadata. */
  metadata?: Record<string, string>;
  /** Timestamp when the action was created. */
  createdAt: string;
  /** Optional template name for payload rendering. */
  template?: string;
  /** Optional attachments. */
  attachments?: Attachment[];
  /** Ed25519 signature over the action's canonical bytes, base64-encoded. */
  signature?: string;
  /** Identifier of the key that produced the signature. */
  signerId?: string;
  /**
   * Optional key identifier for rotation. When the same `signerId`
   * has multiple active keys on the server, `kid` selects the
   * specific key to verify against. Discoverable via
   * `GET /.well-known/acteon-signing-keys`.
   */
  kid?: string;
}

/**
 * Create a new action with auto-generated ID.
 */
export function createAction(provider: string, actionType: string, payload: Record<string, unknown>, options?: {
    id?: string;
    dedupKey?: string;
    metadata?: Record<string, string>;
    createdAt?: string;
    template?: string;
    attachments?: Attachment[];
  }
): Action {
  return {id: options?.id ?? randomUUID(), provider, actionType, payload, dedupKey: options?.dedupKey, metadata: options?.metadata, createdAt: options?.createdAt ?? new Date().toISOString(), template: options?.template, attachments: options?.attachments
  };
}

/**
 * Convert an Action to the API request format.
 */
export function actionToRequest(action: Action): Record<string, unknown> {
  const result: Record<string, unknown> = {id: action.id, provider: action.provider, action_type: action.actionType, payload: action.payload, created_at: action.createdAt
  };
  if (action.dedupKey) {
    result.dedup_key = action.dedupKey;
  }
  if (action.metadata) {
    result.metadata = action.metadata;
  }
  if (action.template) {
    result.template = action.template;
  }
  if (action.attachments && action.attachments.length > 0) {
    result.attachments = action.attachments.map(a => ({
      id: a.id,
      name: a.name,
      filename: a.filename,
      content_type: a.contentType,
      data_base64: a.dataBase64,
    }));
  }
  if (action.signature) {
    result.signature = action.signature;
  }
  if (action.signerId) {
    result.signer_id = action.signerId;
  }
  if (action.kid) {
    result.kid = action.kid;
  }
  return result;
}

/**
 * Response from a provider after executing an action.
 */
export interface ProviderResponse {
  status: "success" | "failure" | "partial";
  body: Record<string, unknown>;
  headers: Record<string, string>;
}

/**
 * Outcome of dispatching an action.
 */
/** Retained provider work; this identity must not be resent as a fresh action. */
export interface ProviderWorkPending {
  execution_id: string;
  attempts: number;
  state:
    | { kind: "in_flight" | "reconciliation_required"; attempt_id: string }
    | { kind: "awaiting_retry"; not_before_ms: number };
}

export type ActionOutcome =
  | { type: "provider_pending"; pending: ProviderWorkPending }
  | { type: "grouped"; groupId: string; groupSize: number; notifyAt: string }
  | { type: "state_changed"; fingerprint: string; previousState: string; newState: string; notify: boolean }
  | { type: "pending_approval"; approvalId: string; expiresAt: string; approveUrl: string; rejectUrl: string; notificationSent: boolean }
  | { type: "chain_started"; chainId: string; chainName: string; totalSteps: number; firstStep: string }
  | { type: "circuit_open"; provider: string; fallbackChain: string[] }
  | { type: "recurring_created"; recurringId: string; cronExpr: string; nextExecutionAt: string | null }
  | { type: "silenced"; silenceId: string; matchedRule: string | null }
  | { type: "muted"; interval: string; reason: string; matchedRule: string | null }
  | { type: "executed"; response: ProviderResponse }
  | { type: "deduplicated" }
  | { type: "suppressed"; rule: string }
  | {
      type: "rerouted";
      originalProvider: string;
      newProvider: string;
      response: ProviderResponse;
    }
  | { type: "throttled"; retryAfterSecs: number }
  | { type: "failed"; error: ActionError }
  | { type: "dry_run"; verdict: string; matchedRule?: string; wouldBeProvider: string }
  | { type: "scheduled"; actionId: string; scheduledFor: string }
  | { type: "quota_exceeded"; tenant: string; limit: number; used: number; overageBehavior: string };

/**
 * Error details when an action fails.
 */
export interface ActionError {
  code: string;
  message: string;
  retryable: boolean;
  attempts: number;
}

/**
 * Parse an ActionOutcome from API response.
 */
export function parseActionOutcome(data: unknown): ActionOutcome {
  // Handle string variant (e.g., "Deduplicated")
  if (data === "Deduplicated") {
    return { type: "deduplicated" };
  }

  if (typeof data !== "object" || data === null) {
    return { type: "failed", error: { code: "UNKNOWN", message: "Invalid response", retryable: false, attempts: 0 } };
  }

  const obj = data as Record<string, unknown>;

  if ("ProviderPending" in obj) {
    return { type: "provider_pending", pending: obj.ProviderPending as ProviderWorkPending };
  }

  if ("Executed" in obj) {
    const resp = obj.Executed as Record<string, unknown>;
    return {
      type: "executed",
      response: {
        status: (resp.status as "success" | "failure" | "partial") ?? "success",
        body: (resp.body as Record<string, unknown>) ?? {},
        headers: (resp.headers as Record<string, string>) ?? {},
      },
    };
  }

  if ("Deduplicated" in obj) {
    return { type: "deduplicated" };
  }

  if ("Suppressed" in obj) {
    const suppressed = obj.Suppressed as Record<string, unknown>;
    return { type: "suppressed", rule: (suppressed.rule as string) ?? "" };
  }

  if ("Rerouted" in obj) {
    const rerouted = obj.Rerouted as Record<string, unknown>;
    const resp = (rerouted.response as Record<string, unknown>) ?? {};
    return {
      type: "rerouted",
      originalProvider: (rerouted.original_provider as string) ?? "",
      newProvider: (rerouted.new_provider as string) ?? "",
      response: {
        status: (resp.status as "success" | "failure" | "partial") ?? "success",
        body: (resp.body as Record<string, unknown>) ?? {},
        headers: (resp.headers as Record<string, string>) ?? {},
      },
    };
  }

  if ("Throttled" in obj) {
    const throttled = obj.Throttled as Record<string, unknown>;
    const retryAfter = (throttled.retry_after as Record<string, number>) ?? {};
    const secs = (retryAfter.secs ?? 0) + (retryAfter.nanos ?? 0) / 1e9;
    return { type: "throttled", retryAfterSecs: secs };
  }

  if ("Failed" in obj) {
    const failed = obj.Failed as Record<string, unknown>;
    return {
      type: "failed",
      error: {
        code: (failed.code as string) ?? "UNKNOWN",
        message: (failed.message as string) ?? "Unknown error",
        retryable: (failed.retryable as boolean) ?? false,
        attempts: (failed.attempts as number) ?? 0,
      },
    };
  }

  if ("DryRun" in obj) {
    const dryRun = obj.DryRun as Record<string, unknown>;
    return {
      type: "dry_run",
      verdict: (dryRun.verdict as string) ?? "",
      matchedRule: dryRun.matched_rule as string | undefined,
      wouldBeProvider: (dryRun.would_be_provider as string) ?? "",
    };
  }

  if ("Scheduled" in obj) {
    const scheduled = obj.Scheduled as Record<string, unknown>;
    return {
      type: "scheduled",
      actionId: (scheduled.action_id as string) ?? "",
      scheduledFor: (scheduled.scheduled_for as string) ?? "",
    };
  }

  if ("QuotaExceeded" in obj) {
    const quota = obj.QuotaExceeded as Record<string, unknown>;
    return {
      type: "quota_exceeded",
      tenant: (quota.tenant as string) ?? "",
      limit: (quota.limit as number) ?? 0,
      used: (quota.used as number) ?? 0,
      overageBehavior: (quota.overage_behavior as string) ?? "",
    };
  }

  if ("Grouped" in obj) {
    const value = obj.Grouped as Record<string, unknown>;
    return { type: "grouped",
      groupId: value.group_id as string,
      groupSize: value.group_size as number,
      notifyAt: value.notify_at as string,
    };
  }

  if ("StateChanged" in obj) {
    const value = obj.StateChanged as Record<string, unknown>;
    return { type: "state_changed",
      fingerprint: value.fingerprint as string,
      previousState: value.previous_state as string,
      newState: value.new_state as string,
      notify: value.notify as boolean,
    };
  }

  if ("PendingApproval" in obj) {
    const value = obj.PendingApproval as Record<string, unknown>;
    return { type: "pending_approval",
      approvalId: value.approval_id as string,
      expiresAt: value.expires_at as string,
      approveUrl: value.approve_url as string,
      rejectUrl: value.reject_url as string,
      notificationSent: value.notification_sent as boolean,
    };
  }

  if ("ChainStarted" in obj) {
    const value = obj.ChainStarted as Record<string, unknown>;
    return { type: "chain_started",
      chainId: value.chain_id as string,
      chainName: value.chain_name as string,
      totalSteps: value.total_steps as number,
      firstStep: value.first_step as string,
    };
  }

  if ("CircuitOpen" in obj) {
    const value = obj.CircuitOpen as Record<string, unknown>;
    return { type: "circuit_open",
      provider: value.provider as string,
      fallbackChain: ((value.fallback_chain as string[] | undefined) ?? []),
    };
  }

  if ("RecurringCreated" in obj) {
    const value = obj.RecurringCreated as Record<string, unknown>;
    return { type: "recurring_created",
      recurringId: value.recurring_id as string,
      cronExpr: value.cron_expr as string,
      nextExecutionAt: ((value.next_execution_at as string | undefined) ?? null),
    };
  }

  if ("Silenced" in obj) {
    const value = obj.Silenced as Record<string, unknown>;
    return { type: "silenced",
      silenceId: value.silence_id as string,
      matchedRule: ((value.matched_rule as string | undefined) ?? null),
    };
  }

  if ("Muted" in obj) {
    const value = obj.Muted as Record<string, unknown>;
    return { type: "muted",
      interval: value.interval as string,
      reason: value.reason as string,
      matchedRule: ((value.matched_rule as string | undefined) ?? null),
    };
  }

  return { type: "failed", error: { code: "UNKNOWN", message: "Unknown outcome", retryable: false, attempts: 0 } };
}

/**
 * Error response from the API.
 */
export interface ErrorResponse {
  code: string;
  message: string;
  retryable: boolean;
}

/**
 * Result from a batch dispatch operation.
 */
export type BatchResult =
  | { success: true; outcome: ActionOutcome }
  | { success: false; error: ErrorResponse };

/**
 * Parse a BatchResult from API response.
 */
export function parseBatchResult(data: unknown): BatchResult {
  if (data === "Deduplicated") return { success: true, outcome: { type: "deduplicated" } };
  if (typeof data !== "object" || data === null) {
    return { success: false, error: { code: "UNKNOWN", message: "Invalid response", retryable: false } };
  }

  const obj = data as Record<string, unknown>;
  if ("error" in obj) {
    const err = obj.error as Record<string, unknown>;
    return {
      success: false,
      error: {
        code: (err.code as string) ?? "UNKNOWN",
        message: (err.message as string) ?? "Unknown error",
        retryable: (err.retryable as boolean) ?? false,
      },
    };
  }

  return { success: true, outcome: parseActionOutcome(data) };
}

/**
 * Information about a loaded rule.
 */
export interface RuleInfo {
  name: string;
  priority: number;
  enabled: boolean;
  description?: string;
}

/**
 * Result of reloading rules.
 */
export interface ReloadResult {
  loaded: number;
  errors: string[];
}

// =============================================================================
// Rule Playground Types
// =============================================================================

/**
 * Request to evaluate rules against a test action without dispatching.
 */
export interface EvaluateRulesRequest {
  provider: string;
  action_type: string;
  payload: Record<string, unknown>;
  metadata?: Record<string, string>;
  include_disabled?: boolean;
  evaluate_all?: boolean;
  evaluate_at?: string | null;
  mock_state?: Record<string, string>;
}

/**
 * Details about a semantic match evaluation performed during rule evaluation.
 */
export interface SemanticMatchDetail {
  /** The text extracted from the action payload for semantic comparison. */
  extracted_text: string;
  /** The topic the rule is matching against. */
  topic: string;
  /** The computed similarity score between the extracted text and the topic. */
  similarity: number;
  /** The threshold the similarity must meet for a match. */
  threshold: number;
}

/**
 * Trace entry for a single rule evaluation.
 */
export interface RuleTraceEntry {
  rule_name: string;
  priority: number;
  enabled: boolean;
  condition_display: string;
  result: 'matched' | 'not_matched' | 'skipped' | 'error';
  evaluation_duration_us: number;
  action: string;
  source: string;
  description?: string;
  skip_reason?: string;
  error?: string;
  /** Details about semantic match evaluation, if the rule uses semantic matching. */
  semantic_details?: SemanticMatchDetail;
  /** JSON merge patch produced by a Modify rule in evaluate_all mode. */
  modify_patch?: Record<string, unknown>;
  /** Cumulative payload after applying this rule's merge patch. */
  modified_payload_preview?: Record<string, unknown>;
}

/**
 * Response from the rule evaluation playground.
 */
export interface EvaluateRulesResponse {
  verdict: string;
  matched_rule?: string;
  has_errors: boolean;
  total_rules_evaluated: number;
  total_rules_skipped: number;
  evaluation_duration_us: number;
  trace: RuleTraceEntry[];
  context: {
    time: Record<string, unknown>;
    environment_keys: string[];
    effective_timezone?: string;
    /** State keys that were actually accessed during rule evaluation. */
    accessed_state_keys?: string[];
  };
  modified_payload?: Record<string, unknown>;
}

/**
 * Query parameters for audit search.
 *
 * Prefer `cursor` over `offset` for deep pagination — large offsets
 * degrade linearly on every backend. Pass the `nextCursor` returned by
 * a prior {@link AuditPage} back in here to fetch the next page in
 * O(limit) time. Treat the cursor as opaque.
 */
export interface AuditQuery {
  provider?: string;
  actionType?: string;
  outcome?: string;
  limit?: number;
  offset?: number;
  cursor?: string;
}

/**
 * Convert AuditQuery to URL search params.
 */
export function auditQueryToParams(query: AuditQuery): URLSearchParams {
  const params = new URLSearchParams();

  if (query.provider) params.set("provider", query.provider);
  if (query.actionType) params.set("action_type", query.actionType);
  if (query.outcome) params.set("outcome", query.outcome);
  if (query.limit !== undefined) params.set("limit", query.limit.toString());
  if (query.offset !== undefined) params.set("offset", query.offset.toString());
  if (query.cursor !== undefined) params.set("cursor", query.cursor);
  return params;
}

/**
 * An audit record.
 */
export interface AuditRecord {
  id: string;
  actionId: string;
  namespace: string;
  tenant: string;
  provider: string;
  actionType: string;
  verdict: string;
  outcome: string;
  matchedRule?: string;
  durationMs: number;
  dispatchedAt: string;
  /** SHA-256 hex digest of the canonicalized record content (compliance mode). */
  recordHash?: string;
  /** Hash of the previous record in the chain (compliance mode). */
  previousHash?: string;
  /** Monotonic sequence number within the (namespace, tenant) pair (compliance mode). */
  sequenceNumber?: number;
}

/**
 * Parse an AuditRecord from API response.
 */
export function parseAuditRecord(data: Record<string, unknown>): AuditRecord {
  return {
    id: data.id as string,
    actionId: data.action_id as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    provider: data.provider as string,
    actionType: data.action_type as string,
    verdict: data.verdict as string,
    outcome: data.outcome as string,
    matchedRule: data.matched_rule as string | undefined,
    durationMs: data.duration_ms as number,
    dispatchedAt: data.dispatched_at as string,
    recordHash: data.record_hash as string | undefined,
    previousHash: data.previous_hash as string | undefined,
    sequenceNumber: data.sequence_number as number | undefined,
  };
}

/**
 * Paginated audit results.
 *
 * `total` is omitted when the backend skipped the count (always the
 * case when paginating with a cursor). `nextCursor` is omitted when
 * this page is the last; otherwise pass it back into
 * {@link AuditQuery.cursor} to resume.
 */
export interface AuditPage {
  records: AuditRecord[];
  total?: number;
  limit: number;
  offset: number;
  nextCursor?: string;
}

/**
 * Parse an AuditPage from API response.
 */
export function parseAuditPage(data: Record<string, unknown>): AuditPage {
  const records = data.records as Record<string, unknown>[];
  return {
    records: records.map(parseAuditRecord),
    total: data.total as number | undefined,
    limit: data.limit as number,
    offset: data.offset as number,
    nextCursor: data.next_cursor as string | undefined,
  };
}
