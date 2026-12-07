import { dlqEntryPath, parseDlqRecord, parseDlqPage, parseDlqClaim,
  type DlqRecord, type DlqPageResponse, type DlqClaimResponse, type ListDlqParams,
  type DlqClaimRequest, type DlqAcknowledgeRequest, type DlqDiscardRequest, type DlqResolveRequest,
} from "./dlq_recovery.js";
import { parseRegistryProjection, parseRegistryMutationReceipt, type RegistryProjection, type GovernanceRegistryMutationRequest, type GovernanceRegistryProjectionView, type GovernanceRegistryMutationReceipt } from "./governance.js";
import { AGENT_EXECUTION_CONTEXT_HEADER, AGENT_SOURCE_CONTEXT_HEADER, agentExecutionContext, agentPeerAuthorizationReceipt, agentPeerCancelReceipt, agentPeerContinuationReceipt, agentPeerOptions, agentPeerReceipt, agentProviderAbort, agentSource, agentTask, agentServiceBase, agentServiceRpcBase, agentServicePushConfig, agentServicePushConfigPage, agentServiceTaskPage, assertUnboundPeerResponse, type AgentPeerAuthorizationReceipt, type AgentPeerCancelReceipt, type AgentPeerContinuationReceipt, type AgentPeerSelectionOption, type AgentPeerSendReceipt, type AgentServiceA2aFrame, type AgentServiceListOptions, type AgentServicePushConfig, type AgentServicePushConfigInput, type AgentServicePushConfigPage, type AgentServiceReceipt, type AgentServiceStopReceipt, type AgentServiceTaskPage } from "./agent_services.js";
import { parseProviderHistoryReceipt, type ProviderHistoryReceipt, type ProviderReconciliationCorrelation, type ProviderReconciliationRequest } from "./governance.js";
import { parseProviderExecutionHistory, type ProviderExecutionHistory, type ProviderExecutionHistoryWire } from "./governance.js";
import type { WorkforceScopeView, WorkforceChangeRequest } from "./workforce.js";
import type { AbandonFederationDeliveryRequest, FederationDeliveryEvidence, FederationDeliveryEvidencePage, FederationExportReceipt, FederationFinalityCorrelation, FederationImportReceipt, GovernanceScopeView, GovernanceChangeReceipt, PublishFederationTrustRequest, PublishGovernancePermitRequest, ReconcileFederationDeliveryRequest, RevokeFederationTrustRequest, SignedFederationCapabilityCard, SignedFederationEnvelopeDeclaration, SignedFederationInvocationDeclaration, GovernanceInterventionRequest } from "./governance.js";
import { platformRequestParts, type PlatformOperation, type PlatformRequestOptions } from "./platform.js";
/**
 * HTTP client for the Acteon action gateway.
 */

import {
  CredentialIdentity,
  parseCredentialIdentity,
  Action,
  ActionOutcome,
  AuditPage,
  AuditQuery,
  AuditRecord,
  BatchResult,
  ReloadResult,
  RuleInfo,
  EvaluateRulesRequest,
  EvaluateRulesResponse,
  EventQuery,
  EventState,
  EventListResponse,
  TransitionResponse,
  GroupListResponse,
  GroupDetail,
  FlushGroupResponse,
  ApprovalActionResponse,
  ApprovalStatus,
  ApprovalListResponse,
  ReplayResult,
  ReplaySummary,
  ReplayQuery,
  CreateRecurringAction,
  CreateRecurringResponse,
  RecurringFilter,
  ListRecurringResponse,
  RecurringDetail,
  UpdateRecurringAction,
  ListChainsResponse,
  ChainDetailResponse,
  DlqStatsResponse,
  DlqDrainResponse,
  SseEvent,
  SubscribeOptions,
  StreamOptions,
  actionToRequest,
  auditQueryToParams,
  eventQueryToParams,
  parseActionOutcome,
  parseAuditPage,
  parseAuditRecord,
  parseBatchResult,
  parseEventState,
  parseEventListResponse,
  parseTransitionResponse,
  parseGroupListResponse,
  parseGroupDetail,
  parseFlushGroupResponse,
  parseApprovalActionResponse,
  parseApprovalStatus,
  parseApprovalListResponse,
  parseReplayResult,
  parseReplaySummary,
  replayQueryToParams,
  createRecurringActionToRequest,
  parseCreateRecurringResponse,
  recurringFilterToParams,
  parseListRecurringResponse,
  parseRecurringDetail,
  updateRecurringActionToRequest,
  SwarmRunFilter,
  SwarmRunSnapshot,
  ListSwarmRunsResponse,
  swarmRunFilterToParams,
  parseSwarmRunSnapshot,
  parseListSwarmRunsResponse,
  parseListChainsResponse,
  parseChainDetailResponse,
  DagResponse,
  parseDagResponse,
  ChainHistoryResponse,
  parseChainHistoryResponse,
  parseDlqStatsResponse,
  parseDlqDrainResponse,
  CreateQuotaRequest,
  createQuotaRequestToApi,
  UpdateQuotaRequest,
  updateQuotaRequestToApi,
  QuotaPolicy,
  parseQuotaPolicy,
  ListQuotasResponse,
  parseListQuotasResponse,
  QuotaUsage,
  parseQuotaUsage,
  CreateSilenceRequest,
  createSilenceRequestToApi,
  UpdateSilenceRequest,
  updateSilenceRequestToApi,
  Silence,
  parseSilence,
  ListSilencesResponse,
  parseListSilencesResponse,
  CreateTimeIntervalRequest,
  createTimeIntervalRequestToApi,
  UpdateTimeIntervalRequest,
  updateTimeIntervalRequestToApi,
  TimeInterval,
  parseTimeInterval,
  ListTimeIntervalsResponse,
  parseListTimeIntervalsResponse,
  CreateRetentionRequest,
  createRetentionRequestToApi,
  UpdateRetentionRequest,
  updateRetentionRequestToApi,
  RetentionPolicy,
  parseRetentionPolicy,
  ListRetentionResponse,
  parseListRetentionResponse,
  ListProviderHealthResponse,
  parseListProviderHealthResponse,
  WasmPlugin,
  RegisterPluginRequest,
  registerPluginRequestToApi,
  ListPluginsResponse,
  parseListPluginsResponse,
  parseWasmPlugin,
  PluginInvocationRequest,
  PluginInvocationResponse,
  parsePluginInvocationResponse,
  ComplianceStatus,
  parseComplianceStatus,
  HashChainVerification,
  parseHashChainVerification,
  VerifyHashChainRequest,
  TemplateInfo,
  parseTemplateInfo,
  CreateTemplateRequest,
  createTemplateRequestToApi,
  UpdateTemplateRequest,
  updateTemplateRequestToApi,
  ListTemplatesResponse,
  parseListTemplatesResponse,
  TemplateProfileInfo,
  parseTemplateProfileInfo,
  CreateProfileRequest,
  createProfileRequestToApi,
  UpdateProfileRequest,
  updateProfileRequestToApi,
  ListProfilesResponse,
  parseListProfilesResponse,
  RenderPreviewRequest,
  RenderPreviewResponse,
  parseRenderPreviewResponse,
  AnalyticsQuery,
  AnalyticsResponse,
  analyticsQueryToParams,
  parseAnalyticsResponse,
  CoverageQuery,
  CoverageReport,
  parseCoverageReport,
  SigningKeysResponse,
  parseSigningKeysResponse,
} from "./models.js";
import { ApiError, ConnectionError, HttpError } from "./errors.js";
import {
  A2A_HEADERS,
  A2A_PROTOCOL_VERSION,
  a2aSegment,
  unwrapJsonRpc,
  type JsonRpcReply,
} from "./a2a.js";
import {
  type EnqueueTaskOptions,
  type PollTasksOptions,
  type WorkerTask,
  type WorkerTaskStatus,
  completeTaskBody,
  enqueueTaskBody,
  failTaskBody,
  heartbeatTaskBody,
  parseTaskListResponse,
  parseWorkerTask,
  pollTasksBody,
} from "./queues.js";
import {
  type ExecutionHistory,
  type RecordCheckpointResponse,
  type StartChildOptions,
  type StartWorkflowOptions,
  type WorkflowExecution,
  type WorkflowStatus,
  parseExecutionHistory,
  parseRecordCheckpointResponse,
  parseWorkflowExecution,
  parseWorkflowExecutionListResponse,
  startWorkflowBody,
} from "./workflows.js";
import { readFileSync } from "node:fs";
import { Agent as HttpsAgent } from "node:https";
import {
  type AppendBusConversationMessage,
  type BusAgent,
  type BusApprovalDecision,
  type BusApprovalDecisionResponse,
  type BusApprovalStatus,
  type BusApprovalView,
  type BusConsumeItem,
  type ReconnectConfig,
  type BusConversation,
  type BusLag,
  type BusReplayResponse,
  type BusSchema,
  type BusStreamEnvelopeReceipt,
  type BusStreamItem,
  type BusSubscription,
  type BusToolEnvelopeReceipt,
  type BusToolResultLookup,
  type BusToolResultLookupParams,
  type BusTopic,
  type CreateBusConversation,
  type CreateBusSubscription,
  type CreateBusTopic,
  type PostBusStreamChunk,
  type PostBusStreamEnd,
  type PostBusToolCall,
  type PostBusToolCallOutcome,
  type PostBusToolResult,
  type PublishBusMessage,
  type PublishReceipt,
  type RegisterBusAgent,
  type RegisterBusSchema,
  type SetBusAgentAdminState,
  appendBusConversationMessageBody,
  busApprovalDecisionBody,
  busToolResultLookupParams,
  createBusConversationBody,
  createBusSubscriptionBody,
  createBusTopicBody,
  parseBusAgent,
  parseBusApprovalDecisionResponse,
  parseBusApprovalParkedReceipt,
  parseBusApprovalView,
  parseBusConsumedMessage,
  parseBusConversation,
  parseBusLag,
  parseBusReplayResponse,
  parseBusSchema,
  parseBusStreamEnvelopeReceipt,
  parseBusSubscription,
  parseBusToolEnvelopeReceipt,
  parseBusToolResultLookup,
  parseBusTopic,
  parsePublishReceipt,
  parseStreamChunkEnvelope,
  parseStreamEndEnvelope,
  postBusStreamChunkBody,
  postBusStreamEndBody,
  postBusToolCallBody,
  postBusToolResultBody,
  publishBusMessageBody,
  registerBusAgentBody,
  registerBusSchemaBody,
  setBusAgentAdminStateBody,
} from "./bus_models.js";

/**
 * Configuration options for the Acteon client.
 */
/** Explicit reference to an issued permit; the server validates current authority. */

export interface PermitReference {
  id: string;
  acceptedRevision: number;
}

/** Existing verified authority for one delegated agent-service invocation. */
export interface AgentServiceParentOptions {
  executionContext: string;
  permits: PermitReference[];
}

export interface DispatchOptions {
  dryRun?: boolean;
  permits?: PermitReference[];
}

export async function dispatchError(response: Response): Promise<never> {
  const body = await response.text();
  let data: Record<string, unknown> | undefined;
  try { data = JSON.parse(body); } catch { /* preserve non-JSON HTTP errors */ }
  if (data && typeof data.code === "string" && typeof data.message === "string") {
    throw new ApiError(data.code, data.message, data.retryable === true);
  }
  throw new HttpError(response.status, body);
}

export function permitHeaders(permits?: PermitReference[]): Record<string, string> | undefined {
  if (permits === undefined) return undefined;
  return { "x-acteon-execution-permits": JSON.stringify(permits.map(p => {
    if (!Number.isSafeInteger(p.acceptedRevision) || p.acceptedRevision <= 0) {
      throw new RangeError("Permit revision must be a positive safe integer");
    }
    return { id: p.id, accepted_revision: p.acceptedRevision };
  })) };
}

export interface ActeonClientOptions {
  /** Request timeout in milliseconds. Default: 30000. */
  timeout?: number;
  /** Optional API key for authentication. */
  apiKey?: string;
  /** Path to a custom CA certificate file (PEM) for server verification. */
  caCertPath?: string;
  /** Path to client certificate file (PEM) for mTLS. */
  clientCertPath?: string;
  /** Path to client private key file (PEM) for mTLS. */
  clientKeyPath?: string;
  /** Skip certificate verification (dev/test only). Default: true. */
  rejectUnauthorized?: boolean;
}

/**
 * HTTP client for the Acteon action gateway.
 *
 * @example
 * ```typescript
 * const client = new ActeonClient("http://localhost:8080");
 *
 * if (await client.health()) {
 *   const action = createAction(
 *     "email",
 *     "send_notification",
 *     { to: "user@example.com", subject: "Hello" }
 *   );
 *   const outcome = await client.dispatch(action);
 *   console.log(`Outcome: ${outcome.type}`);
 * }
 * ```
 */
/**
 * Internal envelope yielded by `connectBusSse`. Either a complete
 * SSE frame or a keep-alive comment (which the bus consumers surface
 * to callers as a liveness signal).
 */
export type BusSseEnvelope =
  | { kind: "frame"; event?: string; id?: string; data: string }
  | { kind: "keepAlive" };

export function decodeJsonOrPassthrough(data: string): unknown {
  try {
    return JSON.parse(data);
  } catch {
    return data;
  }
}

/**
 * Exponential backoff capped at `maxBackoffMs`. The shift is bounded
 * at 20 so wild attempt counters can't overflow; matches the Rust
 * client's `backoff_for`.
 */
export function reconnectBackoffMs(
  attempt: number,
  initialBackoffMs: number,
  maxBackoffMs: number,
): number {
  const shift = Math.min(attempt, 20);
  const exp = initialBackoffMs * Math.pow(2, shift);
  return Math.min(exp, maxBackoffMs);
}

export function extractErrorMessage(data: string): string {
  const decoded = decodeJsonOrPassthrough(data);
  if (
    typeof decoded === "object" &&
    decoded !== null &&
    typeof (decoded as Record<string, unknown>).error === "string"
  ) {
    return (decoded as Record<string, unknown>).error as string;
  }
  return data;
}


export class ActeonClientBase {
  protected readonly baseUrl: string;
  protected readonly timeout: number;
  protected readonly apiKey?: string;
  protected readonly dispatcher?: any;

  constructor(baseUrl: string, options: ActeonClientOptions = {}) {
    this.baseUrl = baseUrl.replace(/\/$/, "");
    this.timeout = options.timeout ?? 30000;
    this.apiKey = options.apiKey;

    if (options.caCertPath || options.clientCertPath || options.rejectUnauthorized === false) {
      const agentOptions: Record<string, unknown> = { keepAlive: true };
      if (options.caCertPath) {
        agentOptions.ca = readFileSync(options.caCertPath);
      }
      if (options.clientCertPath && options.clientKeyPath) {
        agentOptions.cert = readFileSync(options.clientCertPath);
        agentOptions.key = readFileSync(options.clientKeyPath);
      }
      if (options.rejectUnauthorized === false) {
        agentOptions.rejectUnauthorized = false;
      }
      this.dispatcher = new HttpsAgent(agentOptions);
    }
  }

  protected headers(): Record<string, string> {
    const headers: Record<string, string> = {
      "Content-Type": "application/json",
    };
    if (this.apiKey) {
      headers["Authorization"] = `Bearer ${this.apiKey}`;
    }
    return headers;
  }

  protected async request(
    method: string,
    path: string,
    options?: {
      body?: unknown;
      params?: URLSearchParams;
      extraHeaders?: Record<string, string>;
      redirect?: "error" | "follow" | "manual";
      /**
       * When true, suppress the `Authorization` header. Used by the
       * A2A unauthenticated discovery endpoint
       * (`/.well-known/agent.json`), which per spec is anonymous.
       */
      skipAuth?: boolean;
    }
  ): Promise<Response> {
    let url = `${this.baseUrl}${path}`;
    if (options?.params?.size) {
      url += `?${options.params.toString()}`;
    }

    const controller = new AbortController();
    const timeoutId = setTimeout(() => controller.abort(), this.timeout);

    try {
      const baseHeaders = options?.skipAuth
        ? { "Content-Type": "application/json" }
        : this.headers();
      const headers: Record<string, string> = {
        ...baseHeaders,
        ...(options?.extraHeaders ?? {}),
      };
      const fetchOptions: RequestInit & { dispatcher?: unknown } = {
        method,
        headers,
        redirect: options?.redirect ?? "follow",
        body: options?.body !== undefined ? JSON.stringify(options.body) : undefined,
        signal: controller.signal,
      };
      if (this.dispatcher) {
        (fetchOptions as Record<string, unknown>).dispatcher = this.dispatcher;
      }
      const response = await fetch(url, fetchOptions);
      return response;
    } catch (error) {
      if (error instanceof Error) {
        if (error.name === "AbortError") {
          throw new ConnectionError("Request timed out");
        }
        throw new ConnectionError(error.message);
      }
      throw new ConnectionError("Unknown error");
    } finally {
      clearTimeout(timeoutId);
    }
  }

  /** Persist a CDC change. Preserve changeId and revision across retries. */
  async ingestTimelineChange(change: Record<string, unknown>): Promise<unknown> {
    return this.platformRequest("timeline_ingest", { body: { change } });
  }
  /** Search current event versions; query.filter accepts the timeline CEL subset. */
  async queryTimeline(query: Record<string, unknown> = {}): Promise<unknown> {
    return this.platformRequest("timeline_query", { body: { query } });
  }
  async getTimelineEvent(source: string, eventId: string): Promise<unknown> {
    return this.platformRequest("timeline_get", { path: { source, eventId } });
  }

  /** Complete finite HTTP API, using wire field names. Never automatically retries. */
  async platformRequest(operation: PlatformOperation, options: PlatformRequestOptions = {}): Promise<unknown> {
    const parts = platformRequestParts(operation, options);
    const response = await this.request(parts.method, parts.path, { params: parts.params, body: options.body, redirect: operation === "governance_mutate_registry" || operation === "governance_registry_projection" ? "error" : "follow" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.status === 204) return null;
    return parts.response === "text" ? response.text() : response.json();
  }

  /** Inspect this credential's stable principal binding. */
  async identity(): Promise<CredentialIdentity> {
    return parseCredentialIdentity(await this.platformRequest("auth_identity") as Record<string, unknown>);
  }

  // =========================================================================
  // SSE Helpers (private)
  // =========================================================================

  /**
   * Connect to an SSE endpoint and yield parsed events.
   */
  protected async *connectSse(
    path: string,
    params?: URLSearchParams,
    extraHeaders?: Record<string, string>
  ): AsyncGenerator<SseEvent, void, undefined> {
    let url = `${this.baseUrl}${path}`;
    if (params && params.toString()) {
      url += `?${params.toString()}`;
    }

    const headers: Record<string, string> = {
      Accept: "text/event-stream",
    };
    if (this.apiKey) {
      headers["Authorization"] = `Bearer ${this.apiKey}`;
    }
    if (extraHeaders) {
      Object.assign(headers, extraHeaders);
    }

    const response = await fetch(url, {
      method: "GET",
      headers,
    });

    if (!response.ok) {
      throw new HttpError(response.status, `SSE connection failed: ${path}`);
    }

    if (!response.body) {
      throw new ConnectionError("Response body is null");
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let currentEvent = "";
    let currentId = "";
    let currentData: string[] = [];

    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;

        buffer += decoder.decode(value, { stream: true });
        const lines = buffer.split("\n");
        // Keep the last incomplete line in the buffer.
        buffer = lines.pop() ?? "";

        for (const raw of lines) {
          // Strip a trailing CR — splitting on `\n` alone leaves bare
          // `\r` on every line when an intermediary normalises to CRLF.
          const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw;
          if (line === "") {
            // Empty line signals end of an event.
            if (currentData.length > 0) {
              const dataStr = currentData.join("\n");
              let parsedData: unknown;
              try {
                parsedData = JSON.parse(dataStr);
              } catch {
                parsedData = dataStr;
              }
              yield {
                event: currentEvent || "message",
                id: currentId,
                data: parsedData,
              };
            }
            currentEvent = "";
            currentId = "";
            currentData = [];
          } else if (line.startsWith("event:")) {
            currentEvent = line.slice(6).trim();
          } else if (line.startsWith("id:")) {
            currentId = line.slice(3).trim();
          } else if (line.startsWith("data:")) {
            currentData.push(line.slice(5).trim());
          }
          // Ignore comments (lines starting with ':') and unknown fields.
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  /** POST one official JSON-RPC request and validate every SSE response frame. */
  protected async *connectAgentA2aSse(
    path: string,
    envelope: Record<string, unknown>,
    requestId: string,
    extraHeaders: Record<string, string>,
    requireSource: boolean,
  ): AsyncGenerator<AgentServiceA2aFrame, void, undefined> {
    const headers = { ...this.headers(), ...A2A_HEADERS, ...extraHeaders, Accept: "text/event-stream" };
    const fetchOptions: RequestInit & { dispatcher?: unknown } = {
      method: "POST",
      headers,
      redirect: "error",
      body: JSON.stringify(envelope),
    };
    if (this.dispatcher) fetchOptions.dispatcher = this.dispatcher;
    let response: Response;
    try {
      response = await fetch(`${this.baseUrl}${path}`, fetchOptions);
    } catch (error) {
      throw new ConnectionError(error instanceof Error ? error.message : "A2A stream connection failed");
    }
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service A2A stream version missing or unsupported");
    if (!response.headers.get("content-type")?.toLowerCase().startsWith("text/event-stream")) throw new Error("agent service did not return an A2A SSE stream");
    if (!response.body) throw new ConnectionError("A2A SSE response body is null");
    const sourceContext = requireSource ? agentSource(response.headers.get(AGENT_SOURCE_CONTEXT_HEADER)) : undefined;
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let data: string[] = [];
    let dataBytes = 0;
    const parse = (): AgentServiceA2aFrame => {
      let value: unknown;
      try { value = JSON.parse(data.join("\n")); } catch { throw new Error("invalid A2A SSE frame"); }
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid A2A SSE frame");
      const rpc = value as Record<string, unknown>;
      if (rpc.jsonrpc !== "2.0" || rpc.id !== requestId) throw new Error("A2A SSE frame request identity mismatch");
      if (rpc.error && typeof rpc.error === "object") {
        const error = rpc.error as Record<string, unknown>;
        throw new Error(`A2A error ${String(error.code ?? "A2A")}: ${String(error.message ?? "stream failed")}`);
      }
      if (!rpc.result || typeof rpc.result !== "object" || Array.isArray(rpc.result)) throw new Error("A2A SSE frame has no object result");
      return Object.freeze({ result: rpc.result as Record<string, unknown>, ...(sourceContext ? { sourceContext } : {}) });
    };
    const consume = (raw: string): AgentServiceA2aFrame | undefined => {
      const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw;
      if (line === "") {
        if (data.length === 0) return undefined;
        const frame = parse();
        data = [];
        dataBytes = 0;
        return frame;
      }
      if (line.startsWith("data:")) {
        const value = line.slice(5).replace(/^ /, "");
        dataBytes += new TextEncoder().encode(value).byteLength;
        if (dataBytes > 2 * 1024 * 1024) throw new Error("A2A SSE frame exceeds 2 MiB");
        data.push(value);
      }
      return undefined;
    };
    try {
      while (true) {
        const { done, value } = await reader.read();
        buffer += decoder.decode(value, { stream: !done });
        const lines = buffer.split("\n");
        buffer = lines.pop() ?? "";
        for (const line of lines) {
          const frame = consume(line);
          if (frame) yield frame;
        }
        if (buffer.length > 2 * 1024 * 1024) throw new Error("A2A SSE line exceeds 2 MiB");
        if (done) break;
      }
      if (buffer) consume(buffer);
      if (data.length > 0) yield parse();
    } finally {
      await reader.cancel().catch(() => undefined);
      reader.releaseLock();
    }
  }

  /**
   * Connect to a bus SSE endpoint and yield raw envelopes (frame or
   * keep-alive). The dispatch `connectSse` silently swallows comments;
   * bus consumers want them as liveness signals, so this private helper
   * reimplements the line protocol with a slightly wider yield type.
   */
  protected async *connectBusSse(
    path: string,
    params?: URLSearchParams,
  ): AsyncGenerator<BusSseEnvelope, void, undefined> {
    let url = `${this.baseUrl}${path}`;
    if (params && params.toString()) url += `?${params.toString()}`;
    const headers: Record<string, string> = { Accept: "text/event-stream" };
    if (this.apiKey) headers["Authorization"] = `Bearer ${this.apiKey}`;

    const response = await fetch(url, { method: "GET", headers });
    if (!response.ok) {
      throw new HttpError(response.status, `bus SSE connection failed: ${path}`);
    }
    if (!response.body) {
      throw new ConnectionError("Response body is null");
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let currentEvent = "";
    let currentId = "";
    let currentData: string[] = [];
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        const lines = buffer.split("\n");
        buffer = lines.pop() ?? "";
        for (const raw of lines) {
          // Strip a trailing CR. The SSE spec accepts `\r\n`, `\r`, or
          // `\n` as line terminators; splitting on `\n` alone leaves a
          // bare `\r` on every line when an intermediary normalises to
          // CRLF — and that breaks the empty-line frame trigger below.
          const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw;
          if (line.startsWith(":")) {
            yield { kind: "keepAlive" };
            continue;
          }
          if (line === "") {
            if (currentData.length > 0 || currentEvent !== "" || currentId !== "") {
              yield {
                kind: "frame",
                event: currentEvent || undefined,
                id: currentId || undefined,
                data: currentData.join("\n"),
              };
            }
            currentEvent = "";
            currentId = "";
            currentData = [];
            continue;
          }
          if (line.startsWith("event:")) currentEvent = line.slice(6).trim();
          else if (line.startsWith("id:")) currentId = line.slice(3).trim();
          else if (line.startsWith("data:")) currentData.push(line.slice(5).trim());
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  protected envelopeToConsumeItem(env: BusSseEnvelope): BusConsumeItem {
    if (env.kind === "keepAlive") return { kind: "keepAlive" };
    const name = env.event ?? "message";
    if (name === "bus.message" || name === "message") {
      const decoded = decodeJsonOrPassthrough(env.data);
      if (typeof decoded !== "object" || decoded === null) {
        throw new ApiError("BUS", `invalid bus.message payload: ${env.data}`, false);
      }
      return {
        kind: "message",
        message: parseBusConsumedMessage(decoded as Record<string, unknown>),
      };
    }
    if (name === "bus.error") {
      return { kind: "error", error: extractErrorMessage(env.data) };
    }
    throw new ApiError(
      "BUS",
      `unexpected SSE event '${name}' on bus subscribe stream`,
      false,
    );
  }

  protected envelopeToStreamItem(env: BusSseEnvelope): BusStreamItem {
    if (env.kind === "keepAlive") return { kind: "keepAlive" };
    const name = env.event ?? "message";
    if (name === "bus.stream.chunk") {
      const decoded = decodeJsonOrPassthrough(env.data);
      if (typeof decoded !== "object" || decoded === null) {
        throw new ApiError("BUS", `invalid stream chunk payload: ${env.data}`, false);
      }
      return {
        kind: "chunk",
        chunk: parseStreamChunkEnvelope(decoded as Record<string, unknown>),
      };
    }
    if (name === "bus.stream.end") {
      const decoded = decodeJsonOrPassthrough(env.data);
      if (typeof decoded !== "object" || decoded === null) {
        throw new ApiError("BUS", `invalid stream end payload: ${env.data}`, false);
      }
      return {
        kind: "end",
        end: parseStreamEndEnvelope(decoded as Record<string, unknown>),
      };
    }
    if (name === "bus.stream.error") {
      return { kind: "error", error: extractErrorMessage(env.data) };
    }
    throw new ApiError(
      "BUS",
      `unexpected SSE event '${name}' on bus stream consumer`,
      false,
    );
  }
}
