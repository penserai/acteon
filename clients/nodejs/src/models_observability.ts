import type { Action } from "./models_core.js";


// =============================================================================
// Chain Types
// =============================================================================

/** Summary of a chain execution for list responses. */
export interface ChainSummary {
  /** Unique chain execution ID. */
  chainId: string;
  /** Name of the chain configuration. */
  chainName: string;
  /** Current status. */
  status: string;
  /** Current step index (0-based). */
  currentStep: number;
  /** Total number of steps. */
  totalSteps: number;
  /** When the chain started. */
  startedAt: string;
  /** When the chain was last updated. */
  updatedAt: string;
  /** Parent chain ID if this is a sub-chain. */
  parentChainId?: string;
}

/** Parse a ChainSummary from API response. */
export function parseChainSummary(data: Record<string, unknown>): ChainSummary {
  return {
    chainId: data.chain_id as string,
    chainName: data.chain_name as string,
    status: data.status as string,
    currentStep: data.current_step as number,
    totalSteps: data.total_steps as number,
    startedAt: data.started_at as string,
    updatedAt: data.updated_at as string,
    parentChainId: data.parent_chain_id as string | undefined,
  };
}

/** Response for listing chain executions. */
export interface ListChainsResponse {
  /** List of chain execution summaries. */
  chains: ChainSummary[];
}

/** Parse a ListChainsResponse from API response. */
export function parseListChainsResponse(data: Record<string, unknown>): ListChainsResponse {
  const chains = data.chains as Record<string, unknown>[];
  return {
    chains: chains.map(parseChainSummary),
  };
}

/** Detailed status of a single chain step. */
export interface ChainStepStatus {
  /** Step name. */
  name: string;
  /** Provider used for this step. */
  provider: string;
  /**
   * Step status: "pending", "running", "completed", "failed", "skipped",
   * "waiting_sub_chain", "waiting_parallel". Parallel sub-steps may also
   * report "cancelled".
   */
  status: string;
  /** Response body from the provider (if completed). */
  responseBody?: unknown;
  /** Error message (if failed). */
  error?: string;
  /** When this step completed. */
  completedAt?: string;
  /** Name of the sub-chain this step triggers, if any. */
  subChain?: string;
  /** ID of the child chain instance spawned by this step, if any. */
  childChainId?: string;
  /** Results from parallel sub-steps, if this is a parallel step. */
  parallelSubSteps?: ChainStepStatus[];
  /** Current attempt number (1-based), if retries are configured. */
  attempt?: number;
  /** Maximum number of retries configured for this step. */
  maxRetries?: number;
}

/** Parse a ChainStepStatus from API response. */
export function parseChainStepStatus(data: Record<string, unknown>): ChainStepStatus {
  const rawSubs = data.parallel_sub_steps as Record<string, unknown>[] | undefined;
  return {
    name: data.name as string,
    provider: data.provider as string,
    status: data.status as string,
    responseBody: data.response_body as unknown | undefined,
    error: data.error as string | undefined,
    completedAt: data.completed_at as string | undefined,
    subChain: data.sub_chain as string | undefined,
    childChainId: data.child_chain_id as string | undefined,
    parallelSubSteps: rawSubs ? rawSubs.map(parseChainStepStatus) : undefined,
    attempt: data.attempt as number | undefined,
    maxRetries: data.max_retries as number | undefined,
  };
}

/** Full detail response for a chain execution. */
export interface ChainDetailResponse {
  /** Durable wait details, including original provider receipt identities. */
  waitState?: Record<string, unknown>;
  /** Unique chain execution ID. */
  chainId: string;
  /** Name of the chain configuration. */
  chainName: string;
  /** Current status. */
  status: string;
  /** Current step index (0-based). */
  currentStep: number;
  /** Total number of steps. */
  totalSteps: number;
  /** Per-step status details. */
  steps: ChainStepStatus[];
  /** When the chain started. */
  startedAt: string;
  /** When the chain was last updated. */
  updatedAt: string;
  /** When the chain will time out. */
  expiresAt?: string;
  /** Reason for cancellation (if cancelled). */
  cancelReason?: string;
  /** Who cancelled the chain (if cancelled). */
  cancelledBy?: string;
  /** The ordered list of step names that were executed (the branch path taken). */
  executionPath?: string[];
  /** Parent chain ID if this is a sub-chain. */
  parentChainId?: string;
  /** IDs of child chains spawned by sub-chain steps. */
  childChainIds?: string[];
}

/** Parse a ChainDetailResponse from API response. */
export function parseChainDetailResponse(data: Record<string, unknown>): ChainDetailResponse {
  const steps = (data.steps as Record<string, unknown>[]) ?? [];
  const executionPath = data.execution_path as string[] | undefined;
  const childChainIds = data.child_chain_ids as string[] | undefined;
  return {
    waitState: data.wait_state as Record<string, unknown> | undefined,
    chainId: data.chain_id as string,
    chainName: data.chain_name as string,
    status: data.status as string,
    currentStep: data.current_step as number,
    totalSteps: data.total_steps as number,
    steps: steps.map(parseChainStepStatus),
    startedAt: data.started_at as string,
    updatedAt: data.updated_at as string,
    expiresAt: data.expires_at as string | undefined,
    cancelReason: data.cancel_reason as string | undefined,
    cancelledBy: data.cancelled_by as string | undefined,
    executionPath: executionPath && executionPath.length > 0 ? executionPath : undefined,
    parentChainId: data.parent_chain_id as string | undefined,
    childChainIds: childChainIds && childChainIds.length > 0 ? childChainIds : undefined,
  };
}

// =============================================================================
// DAG Types (Chain Visualization)
// =============================================================================

/** A node in the chain DAG. */
export interface DagNode {
  /** Node name (step name or sub-chain name). */
  name: string;
  /** Node type: "step" or "sub_chain". */
  nodeType: string;
  /** Provider for this step, if applicable. */
  provider?: string;
  /** Action type for this step, if applicable. */
  actionType?: string;
  /** Name of the sub-chain, if this is a sub-chain node. */
  subChainName?: string;
  /** Current status of this node (for instance DAGs). */
  status?: string;
  /** ID of the child chain instance (for instance DAGs). */
  childChainId?: string;
  /** Nested DAG for sub-chain expansion. */
  children?: DagResponse;
  /** Nested DAG nodes for parallel sub-steps. */
  parallelChildren?: DagNode[];
  /** Join policy for parallel groups ("all" or "any"). */
  parallelJoin?: string;
  /** Current attempt number (1-based), if retries are configured. */
  attempt?: number;
  /** Maximum number of retries configured for this node. */
  maxRetries?: number;
}

/** An edge in the chain DAG. */
export interface DagEdge {
  /** Source node name. */
  source: string;
  /** Target node name. */
  target: string;
  /** Edge label (e.g., branch condition). */
  label?: string;
  /** Whether this edge is on the execution path. */
  onExecutionPath: boolean;
}

/** DAG representation of a chain (config or instance). */
export interface DagResponse {
  /** Chain configuration name. */
  chainName: string;
  /** Chain instance ID (only for instance DAGs). */
  chainId?: string;
  /** Chain status (only for instance DAGs). */
  status?: string;
  /** Nodes in the DAG. */
  nodes: DagNode[];
  /** Edges connecting the nodes. */
  edges: DagEdge[];
  /** Ordered list of step names on the execution path. */
  executionPath: string[];
}

/** Parse a DagNode from API response. */
export function parseDagNode(data: Record<string, unknown>): DagNode {
  const children = data.children as Record<string, unknown> | undefined;
  const rawParallel = data.parallel_children as Record<string, unknown>[] | undefined;
  return {
    name: data.name as string,
    nodeType: data.node_type as string,
    provider: data.provider as string | undefined,
    actionType: data.action_type as string | undefined,
    subChainName: data.sub_chain_name as string | undefined,
    status: data.status as string | undefined,
    childChainId: data.child_chain_id as string | undefined,
    children: children ? parseDagResponse(children) : undefined,
    parallelChildren: rawParallel ? rawParallel.map(parseDagNode) : undefined,
    parallelJoin: data.parallel_join as string | undefined,
    attempt: data.attempt as number | undefined,
    maxRetries: data.max_retries as number | undefined,
  };
}

/** Parse a DagEdge from API response. */
export function parseDagEdge(data: Record<string, unknown>): DagEdge {
  return {
    source: data.source as string,
    target: data.target as string,
    label: data.label as string | undefined,
    onExecutionPath: (data.on_execution_path as boolean) ?? false,
  };
}

/** Parse a DagResponse from API response. */
export function parseDagResponse(data: Record<string, unknown>): DagResponse {
  const nodes = (data.nodes as Record<string, unknown>[]) ?? [];
  const edges = (data.edges as Record<string, unknown>[]) ?? [];
  return {
    chainName: data.chain_name as string,
    chainId: data.chain_id as string | undefined,
    status: data.status as string | undefined,
    nodes: nodes.map(parseDagNode),
    edges: edges.map(parseDagEdge),
    executionPath: (data.execution_path as string[]) ?? [],
  };
}

// =============================================================================
// Chain History Types (Retry Attempts)
// =============================================================================

/** A single execution attempt for a chain step. */
export interface StepAttemptResponse {
  /** Attempt number (1-based). */
  attempt: number;
  /** When this attempt started. */
  startedAt: string;
  /** When this attempt completed (if finished). */
  completedAt?: string;
  /** Whether this attempt succeeded. */
  success: boolean;
  /** Duration in milliseconds. */
  durationMs: number;
  /** Error message (if failed). */
  error?: string;
}

/** Retry history for a single chain step. */
export interface StepHistoryEntry {
  /** Step name. */
  name: string;
  /** Step index (0-based). */
  stepIndex: number;
  /** Current attempt number. */
  currentAttempt: number;
  /** Maximum number of retries configured. */
  maxRetries: number;
  /** List of execution attempts. */
  attempts: StepAttemptResponse[];
}

/** Retry history for a chain execution. */
export interface ChainHistoryResponse {
  /** Unique chain execution ID. */
  chainId: string;
  /** Name of the chain configuration. */
  chainName: string;
  /** Current chain status. */
  status: string;
  /** Per-step retry history. */
  steps: StepHistoryEntry[];
}

/** Parse a StepAttemptResponse from API response. */
export function parseStepAttemptResponse(data: Record<string, unknown>): StepAttemptResponse {
  return {
    attempt: data.attempt as number,
    startedAt: data.started_at as string,
    completedAt: data.completed_at as string | undefined,
    success: data.success as boolean,
    durationMs: data.duration_ms as number,
    error: data.error as string | undefined,
  };
}

/** Parse a StepHistoryEntry from API response. */
export function parseStepHistoryEntry(data: Record<string, unknown>): StepHistoryEntry {
  const attempts = (data.attempts as Record<string, unknown>[]) ?? [];
  return {
    name: data.name as string,
    stepIndex: data.step_index as number,
    currentAttempt: data.current_attempt as number,
    maxRetries: data.max_retries as number,
    attempts: attempts.map(parseStepAttemptResponse),
  };
}

/** Parse a ChainHistoryResponse from API response. */
export function parseChainHistoryResponse(data: Record<string, unknown>): ChainHistoryResponse {
  const steps = (data.steps as Record<string, unknown>[]) ?? [];
  return {
    chainId: data.chain_id as string,
    chainName: data.chain_name as string,
    status: data.status as string,
    steps: steps.map(parseStepHistoryEntry),
  };
}

// =============================================================================
// DLQ Types (Dead-Letter Queue)
// =============================================================================

/** Response for DLQ stats endpoint. */
export interface DlqStatsResponse {
  /** Whether the DLQ is enabled. */
  enabled: boolean;
  /** Number of entries in the DLQ. */
  count: number;
  recoverable: boolean;
  countIsExact: boolean;
}

/** Parse a DlqStatsResponse from API response. */
export function parseDlqStatsResponse(data: Record<string, unknown>): DlqStatsResponse {
  return {
    enabled: data.enabled as boolean,
    count: data.count as number,
    recoverable: (data.recoverable as boolean | undefined) ?? false,
    countIsExact: (data.count_is_exact as boolean | undefined) ?? true,
  };
}

/** A single dead-letter queue entry. */
export interface DlqEntry {
  /** The failed action's unique identifier. */
  actionId: string;
  /** Namespace the action belongs to. */
  namespace: string;
  /** Tenant that owns the action. */
  tenant: string;
  /** Target provider for the action. */
  provider: string;
  /** Action type discriminator. */
  actionType: string;
  /** Human-readable description of the final error. */
  error: string;
  /** Number of execution attempts made. */
  attempts: number;
  /** Unix timestamp (seconds) when the entry was created. */
  timestamp: number;
}

/** Parse a DlqEntry from API response. */
export function parseDlqEntry(data: Record<string, unknown>): DlqEntry {
  return {
    actionId: data.action_id as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    provider: data.provider as string,
    actionType: data.action_type as string,
    error: data.error as string,
    attempts: data.attempts as number,
    timestamp: data.timestamp as number,
  };
}

/** Response for DLQ drain endpoint. */
export interface DlqDrainResponse {
  /** Entries drained from the DLQ. */
  entries: DlqEntry[];
  /** Number of entries drained. */
  count: number;
}

/** Parse a DlqDrainResponse from API response. */
export function parseDlqDrainResponse(data: Record<string, unknown>): DlqDrainResponse {
  const entries = (data.entries as Record<string, unknown>[]) ?? [];
  return {
    entries: entries.map(parseDlqEntry),
    count: data.count as number,
  };
}

// =============================================================================
// SSE Event Types
// =============================================================================

/** Generic SSE event wrapper. */
export interface SseEvent {
  /** The SSE event type (e.g., "action_dispatched", "chain_step_completed"). */
  event: string;
  /** The SSE event ID. */
  id: string;
  /** The parsed JSON data payload. */
  data: unknown;
}

/** Options for the subscribe endpoint. */
export interface SubscribeOptions {
  /** Emit synthetic catch-up events for the entity's current state (default: true). */
  includeHistory?: boolean;
}

/** Options for the stream endpoint. */
export interface StreamOptions {
  /** Filter events by action type. */
  actionType?: string;
  /** Filter events by outcome category (e.g., "executed", "suppressed", "failed"). */
  outcome?: string;
  /** Filter events by stream event type (e.g., "action_dispatched", "group_flushed"). */
  eventType?: string;
  /** Filter events by chain ID. */
  chainId?: string;
  /** Filter events by group ID. */
  groupId?: string;
  /** Filter events by action ID. */
  actionId?: string;
  /** Last event ID for reconnection catch-up. */
  lastEventId?: string;
}

// =============================================================================
// Provider Health Types
// =============================================================================

/** Health and metrics for a single provider. */
export interface ProviderHealthStatus {
  /** Provider name. */
  provider: string;
  /** Whether the provider's health probe passed. */
  healthy: boolean;
  /** Error message from last health check (if any). */
  healthCheckError?: string;
  /** Health sample completion time (milliseconds since epoch). */
  healthCheckedAt?: number;
  /** Maximum server-side sample cache lifetime in milliseconds. */
  healthCacheTtlMs?: number;
  /** Current circuit breaker state (closed, open, half_open). */
  circuitBreakerState?: string;
  /** Total number of requests to this provider. */
  totalRequests: number;
  /** Number of successful requests. */
  successes: number;
  /** Number of failed requests. */
  failures: number;
  /** Success rate as percentage (0-100). */
  successRate: number;
  /** Average request latency in milliseconds. */
  avgLatencyMs: number;
  /** 50th percentile latency in milliseconds. */
  p50LatencyMs: number;
  /** 95th percentile latency in milliseconds. */
  p95LatencyMs: number;
  /** 99th percentile latency in milliseconds. */
  p99LatencyMs: number;
  /** Timestamp of last request (milliseconds since epoch). */
  lastRequestAt?: number;
  /** Last error message (if any). */
  lastError?: string;
}

export function parseProviderHealthStatus(data: Record<string, unknown>): ProviderHealthStatus {
  return {
    provider: data.provider as string,
    healthy: data.healthy as boolean,
    healthCheckError: data.health_check_error as string | undefined,
    healthCheckedAt: data.health_checked_at as number | undefined,
    healthCacheTtlMs: data.health_cache_ttl_ms as number | undefined,
    circuitBreakerState: data.circuit_breaker_state as string | undefined,
    totalRequests: data.total_requests as number,
    successes: data.successes as number,
    failures: data.failures as number,
    successRate: data.success_rate as number,
    avgLatencyMs: data.avg_latency_ms as number,
    p50LatencyMs: data.p50_latency_ms as number,
    p95LatencyMs: data.p95_latency_ms as number,
    p99LatencyMs: data.p99_latency_ms as number,
    lastRequestAt: data.last_request_at as number | undefined,
    lastError: data.last_error as string | undefined,
  };
}

/** Response from listing provider health. */
export interface ListProviderHealthResponse {
  providers: ProviderHealthStatus[];
}

export function parseListProviderHealthResponse(data: Record<string, unknown>): ListProviderHealthResponse {
  const items = data.providers as Record<string, unknown>[];
  return {
    providers: items.map(parseProviderHealthStatus),
  };
}

// =============================================================================
// WASM Plugin Types
// =============================================================================

/** Configuration for a WASM plugin. */
export interface WasmPluginConfig {
  /** Maximum memory in bytes the plugin can use. */
  memoryLimitBytes?: number;
  /** Maximum execution time in milliseconds. */
  timeoutMs?: number;
  /** List of host functions the plugin is allowed to call. */
  allowedHostFunctions?: string[];
}

/** Parse a WasmPluginConfig from API response. */
export function parseWasmPluginConfig(data: Record<string, unknown>): WasmPluginConfig {
  return {
    memoryLimitBytes: data.memory_limit_bytes as number | undefined,
    timeoutMs: data.timeout_ms as number | undefined,
    allowedHostFunctions: data.allowed_host_functions as string[] | undefined,
  };
}

/** A registered WASM plugin. */
export interface WasmPlugin {
  /** Plugin name (unique identifier). */
  name: string;
  /** Optional human-readable description. */
  description?: string;
  /** Plugin status (e.g., "active", "disabled"). */
  status: string;
  /** Whether the plugin is enabled. */
  enabled: boolean;
  /** Plugin resource configuration. */
  config?: WasmPluginConfig;
  /** When the plugin was registered. */
  createdAt: string;
  /** When the plugin was last updated. */
  updatedAt: string;
  /** Number of times the plugin has been invoked. */
  invocationCount: number;
}

/** Parse a WasmPlugin from API response. */
export function parseWasmPlugin(data: Record<string, unknown>): WasmPlugin {
  const configData = data.config as Record<string, unknown> | undefined;
  return {
    name: data.name as string,
    description: data.description as string | undefined,
    status: data.status as string,
    enabled: (data.enabled as boolean) ?? true,
    config: configData ? parseWasmPluginConfig(configData) : undefined,
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    invocationCount: (data.invocation_count as number) ?? 0,
  };
}

/** Request to register a new WASM plugin. */
export interface RegisterPluginRequest {
  /** Plugin name (unique identifier). */
  name: string;
  /** Optional human-readable description. */
  description?: string;
  /** Base64-encoded WASM module bytes. */
  wasmBytes?: string;
  /** Path to the WASM file (server-side). */
  wasmPath?: string;
  /** Plugin resource configuration. */
  config?: WasmPluginConfig;
}

/** Convert a RegisterPluginRequest to the API request format. */
export function registerPluginRequestToApi(req: RegisterPluginRequest): Record<string, unknown> {
  const result: Record<string, unknown> = { name: req.name };
  if (req.description !== undefined) result.description = req.description;
  if (req.wasmBytes !== undefined) result.wasm_bytes = req.wasmBytes;
  if (req.wasmPath !== undefined) result.wasm_path = req.wasmPath;
  if (req.config !== undefined) {
    const config: Record<string, unknown> = {};
    if (req.config.memoryLimitBytes !== undefined) config.memory_limit_bytes = req.config.memoryLimitBytes;
    if (req.config.timeoutMs !== undefined) config.timeout_ms = req.config.timeoutMs;
    if (req.config.allowedHostFunctions !== undefined) config.allowed_host_functions = req.config.allowedHostFunctions;
    result.config = config;
  }
  return result;
}

/** Response from listing WASM plugins. */
export interface ListPluginsResponse {
  plugins: WasmPlugin[];
  count: number;
}

/** Parse a ListPluginsResponse from API response. */
export function parseListPluginsResponse(data: Record<string, unknown>): ListPluginsResponse {
  const items = data.plugins as Record<string, unknown>[];
  return {
    plugins: items.map(parseWasmPlugin),
    count: data.count as number,
  };
}

/** Request to test-invoke a WASM plugin. */
export interface PluginInvocationRequest {
  /** JSON input to pass to the plugin. */
  input: Record<string, unknown>;
  /** The function to invoke (default: "evaluate"). */
  function?: string;
}

/** Response from test-invoking a WASM plugin. */
export interface PluginInvocationResponse {
  /** Whether the plugin evaluation returned true or false. */
  verdict: boolean;
  /** Optional message from the plugin. */
  message?: string;
  /** Optional structured metadata from the plugin. */
  metadata?: Record<string, unknown>;
  /** Execution time in milliseconds. */
  durationMs?: number;
}

/** Parse a PluginInvocationResponse from API response. */
export function parsePluginInvocationResponse(data: Record<string, unknown>): PluginInvocationResponse {
  return {
    verdict: data.verdict as boolean,
    message: data.message as string | undefined,
    metadata: data.metadata as Record<string, unknown> | undefined,
    durationMs: data.duration_ms as number | undefined,
  };
}

// =============================================================================
// Compliance Types (SOC2/HIPAA)
// =============================================================================

/** Compliance mode: "none", "soc2", or "hipaa". */
export type ComplianceMode = "none" | "soc2" | "hipaa";

/** Current compliance configuration status. */
export interface ComplianceStatus {
  mode: ComplianceMode;
  syncAuditWrites: boolean;
  immutableAudit: boolean;
  hashChain: boolean;
}

/** Parse a ComplianceStatus from API response. */
export function parseComplianceStatus(data: Record<string, unknown>): ComplianceStatus {
  return {
    mode: data.mode as ComplianceMode,
    syncAuditWrites: data.sync_audit_writes as boolean,
    immutableAudit: data.immutable_audit as boolean,
    hashChain: data.hash_chain as boolean,
  };
}

/** Result of verifying the integrity of an audit hash chain. */
export interface HashChainVerification {
  valid: boolean;
  recordsChecked: number;
  firstBrokenAt?: string;
  firstRecordId?: string;
  lastRecordId?: string;
}

/** Parse a HashChainVerification from API response. */
export function parseHashChainVerification(data: Record<string, unknown>): HashChainVerification {
  return {
    valid: data.valid as boolean,
    recordsChecked: data.records_checked as number,
    firstBrokenAt: data.first_broken_at as string | undefined,
    firstRecordId: data.first_record_id as string | undefined,
    lastRecordId: data.last_record_id as string | undefined,
  };
}

/** Request body for hash chain verification. */
export interface VerifyHashChainRequest {
  from?: string;
  to?: string;
}

// =============================================================================
// Payload Template Types
// =============================================================================

/** A payload template. */
export interface TemplateInfo {
  id: string;
  name: string;
  namespace: string;
  tenant: string;
  content: string;
  createdAt: string;
  updatedAt: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Parse a TemplateInfo from API response. */
export function parseTemplateInfo(data: Record<string, unknown>): TemplateInfo {
  return {
    id: data.id as string,
    name: data.name as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    content: data.content as string,
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    description: data.description as string | undefined,
    labels: data.labels as Record<string, string> | undefined,
  };
}

/** Request to create a payload template. */
export interface CreateTemplateRequest {
  name: string;
  content: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert a CreateTemplateRequest to the API request format. */
export function createTemplateRequestToApi(req: CreateTemplateRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {name: req.name, content: req.content
  };
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** Request to update a payload template. */
export interface UpdateTemplateRequest {
  content?: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert an UpdateTemplateRequest to the API request format. */
export function updateTemplateRequestToApi(req: UpdateTemplateRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  if (req.content !== undefined) result.content = req.content;
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** Response from listing templates. */
export interface ListTemplatesResponse {
  templates: TemplateInfo[];
  count: number;
  nextCursor?: string;
  examined: number;
  indexMigration: boolean;
}

/** Parse a ListTemplatesResponse from API response. */
export function parseListTemplatesResponse(data: Record<string, unknown>): ListTemplatesResponse {
  const items = data.templates as Record<string, unknown>[];
  return {
    templates: items.map(parseTemplateInfo),
    count: data.count as number,
    nextCursor: data.next_cursor as string | undefined ?? undefined,
    examined: (data.examined as number | undefined) ?? 0,
    indexMigration: (data.index_migration as boolean | undefined) ?? false,
  };
}

/**
 * A field in a template profile.
 * Either an inline string value or a reference to a template via $ref.
 */
export type TemplateProfileField = string | { $ref: string };

/** A template profile that groups multiple templates. */
export interface TemplateProfileInfo {
  id: string;
  name: string;
  namespace: string;
  tenant: string;
  fields: Record<string, TemplateProfileField>;
  createdAt: string;
  updatedAt: string;
  description?: string;
  labels?: Record<string, string>;
}

/** Parse a TemplateProfileInfo from API response. */
export function parseTemplateProfileInfo(data: Record<string, unknown>): TemplateProfileInfo {
  return {
    id: data.id as string,
    name: data.name as string,
    namespace: data.namespace as string,
    tenant: data.tenant as string,
    fields: (data.fields as Record<string, TemplateProfileField>) ?? {},
    createdAt: data.created_at as string,
    updatedAt: data.updated_at as string,
    description: data.description as string | undefined,
    labels: data.labels as Record<string, string> | undefined,
  };
}

/** Request to create a template profile. */
export interface CreateProfileRequest {
  name: string;
  fields: Record<string, TemplateProfileField>;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert a CreateProfileRequest to the API request format. */
export function createProfileRequestToApi(req: CreateProfileRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {name: req.name, fields: req.fields
  };
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** Request to update a template profile. */
export interface UpdateProfileRequest {
  fields?: Record<string, TemplateProfileField>;
  description?: string;
  labels?: Record<string, string>;
}

/** Convert an UpdateProfileRequest to the API request format. */
export function updateProfileRequestToApi(req: UpdateProfileRequest): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  if (req.fields !== undefined) result.fields = req.fields;
  if (req.description !== undefined) result.description = req.description;
  if (req.labels !== undefined) result.labels = req.labels;
  return result;
}

/** Response from listing template profiles. */
export interface ListProfilesResponse {
  profiles: TemplateProfileInfo[];
  count: number;
  nextCursor?: string;
  examined: number;
  indexMigration: boolean;
}

/** Parse a ListProfilesResponse from API response. */
export function parseListProfilesResponse(data: Record<string, unknown>): ListProfilesResponse {
  const items = data.profiles as Record<string, unknown>[];
  return {
    profiles: items.map(parseTemplateProfileInfo),
    count: data.count as number,
    nextCursor: data.next_cursor as string | undefined ?? undefined,
    examined: (data.examined as number | undefined) ?? 0,
    indexMigration: (data.index_migration as boolean | undefined) ?? false,
  };
}

/** Request to render a template profile with payload data. */
export interface RenderPreviewRequest {
  profile: string;
  payload: Record<string, unknown>;
}

/** Response from rendering a template profile. */
export interface RenderPreviewResponse {
  rendered: Record<string, string>;
}

/** Parse a RenderPreviewResponse from API response. */
export function parseRenderPreviewResponse(data: Record<string, unknown>): RenderPreviewResponse {
  return {
    rendered: (data.rendered as Record<string, string>) ?? {},
  };
}

// =============================================================================
// Analytics Types
// =============================================================================

/** Query parameters for the analytics endpoint. */
export interface AnalyticsQuery {
  /** The metric to query (required). */
  metric: "volume" | "outcome_breakdown" | "top_action_types" | "latency" | "error_rate";
  /** Optional provider filter. */
  provider?: string;
  /** Optional action type filter. */
  actionType?: string;
  /** Optional outcome filter. */
  outcome?: string;
  /** Time bucket interval (default "daily"). */
  interval?: "hourly" | "daily" | "weekly" | "monthly";
  /** Optional start of time range (RFC 3339 datetime string). */
  from?: string;
  /** Optional end of time range (RFC 3339 datetime string). */
  to?: string;
  /** Optional grouping dimension (e.g., "provider", "action_type", "outcome"). */
  groupBy?: string;
  /** Optional limit for top-N queries. */
  topN?: number;
}

/** A single time bucket in an analytics response. */
export interface AnalyticsBucket {
  /** ISO 8601 timestamp for the bucket start. */
  timestamp: string;
  /** Number of actions in this bucket. */
  count: number;
  /** Optional group label when group_by is used. */
  group?: string | null;
  /** Average action duration in milliseconds. */
  avgDurationMs?: number | null;
  /** 50th percentile duration in milliseconds. */
  p50DurationMs?: number | null;
  /** 95th percentile duration in milliseconds. */
  p95DurationMs?: number | null;
  /** 99th percentile duration in milliseconds. */
  p99DurationMs?: number | null;
  /** Fraction of actions that failed (0.0 to 1.0). */
  errorRate?: number | null;
}

/** A single entry in a top-N analytics result. */
export interface AnalyticsTopEntry {
  /** The label for this entry (e.g., action type name). */
  label: string;
  /** Number of occurrences. */
  count: number;
  /** Percentage of total. */
  percentage: number;
}

/** Response from the analytics endpoint. */
export interface AnalyticsResponse {
  /** The metric that was queried. */
  metric: string;
  /** The time interval used for bucketing. */
  interval: string;
  /** Start of the queried time range. */
  from: string;
  /** End of the queried time range. */
  to: string;
  /** List of time-series data buckets. */
  buckets: AnalyticsBucket[];
  /** List of top-N entries (for top_action_types metric). */
  topEntries: AnalyticsTopEntry[];
  /** Total count across all buckets. */
  totalCount: number;
}

/** Convert AnalyticsQuery to URL search params. */
export function analyticsQueryToParams(query: AnalyticsQuery): URLSearchParams {
  const params = new URLSearchParams();
  params.set("metric", query.metric);

  if (query.provider) params.set("provider", query.provider);
  if (query.actionType) params.set("action_type", query.actionType);
  if (query.outcome) params.set("outcome", query.outcome);
  if (query.interval) params.set("interval", query.interval);
  if (query.from) params.set("from", query.from);
  if (query.to) params.set("to", query.to);
  if (query.groupBy) params.set("group_by", query.groupBy);
  if (query.topN !== undefined) params.set("top_n", query.topN.toString());
  return params;
}

/** Parse an AnalyticsBucket from a raw JSON object. */
export function parseAnalyticsBucket(data: Record<string, unknown>): AnalyticsBucket {
  return {
    timestamp: data.timestamp as string,
    count: data.count as number,
    group: (data.group as string | null) ?? null,
    avgDurationMs: (data.avg_duration_ms as number | null) ?? null,
    p50DurationMs: (data.p50_duration_ms as number | null) ?? null,
    p95DurationMs: (data.p95_duration_ms as number | null) ?? null,
    p99DurationMs: (data.p99_duration_ms as number | null) ?? null,
    errorRate: (data.error_rate as number | null) ?? null,
  };
}

/** Parse an AnalyticsTopEntry from a raw JSON object. */
export function parseAnalyticsTopEntry(data: Record<string, unknown>): AnalyticsTopEntry {
  return {
    label: data.label as string,
    count: data.count as number,
    percentage: data.percentage as number,
  };
}

/** Parse an AnalyticsResponse from a raw JSON object. */
export function parseAnalyticsResponse(data: Record<string, unknown>): AnalyticsResponse {
  const buckets = (data.buckets as Record<string, unknown>[]) ?? [];
  const topEntries = (data.top_entries as Record<string, unknown>[]) ?? [];
  return {
    metric: data.metric as string,
    interval: data.interval as string,
    from: data.from as string,
    to: data.to as string,
    buckets: buckets.map(parseAnalyticsBucket),
    topEntries: topEntries.map(parseAnalyticsTopEntry),
    totalCount: data.total_count as number,
  };
}
