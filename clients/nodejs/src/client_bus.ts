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

import { ActeonClientObservability } from "./client_observability.js";
import { extractErrorMessage, reconnectBackoffMs } from "./client_base.js";

export class ActeonClientBus extends ActeonClientObservability {
  // ===========================================================================
  // Phase 8b: Agentic bus surface (Phases 1-6c)
  // ===========================================================================

  /** Helper: percent-encode a single path segment. The bus REST
   *  surface treats namespace / tenant / name slots as opaque
   *  strings, so reserved characters like `/` need encoding rather
   *  than slipping through into the URL grammar.
   */
  private busSeg(s: string): string {
    return encodeURIComponent(s);
  }

  /** Helper: read an Acteon-shaped error body, fall back to a plain
   *  HttpError if the body isn't structured.
   */
  private async busThrowFromResponse(response: Response): Promise<never> {
    try {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "BUS",
        (data.error as string) ?? (data.message as string) ?? "bus error",
        false,
      );
    } catch (err) {
      if (err instanceof ApiError) throw err;
      throw new HttpError(response.status, response.statusText || "bus error");
    }
  }

  // --------------- Phase 1: Topics + publish ---------------

  async createBusTopic(req: CreateBusTopic): Promise<BusTopic> {
    const response = await this.request("POST", "/v1/bus/topics", {
      body: createBusTopicBody(req),
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusTopic((await response.json()) as Record<string, unknown>);
  }

  async listBusTopics(): Promise<BusTopic[]> {
    const params = new URLSearchParams();

    const response = await this.request("GET", "/v1/bus/topics", {
      params: params.toString() ? params : undefined,
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as { topics?: Record<string, unknown>[] };
    return (body.topics ?? []).map(parseBusTopic);
  }

  async getBusTopic(name: string): Promise<BusTopic> {
    const { namespace, tenant } = (await this.identity()).scope;
    const topics = await this.listBusTopics();
    const topic = topics.find(t => t.namespace === namespace && t.tenant === tenant && t.name === name);
    if (!topic) throw new HttpError(404, "Bus topic not found");
    return topic;
  }

  async deleteBusTopic(name: string): Promise<void> {
    const topic = await this.getBusTopic(name);
    const response = await this.request("DELETE", `/v1/bus/topics/${this.busSeg(topic.kafkaName)}`);
    if (!response.ok) await this.busThrowFromResponse(response);
  }

  async publishBusMessage(req: PublishBusMessage): Promise<PublishReceipt> {
    const response = await this.request("POST", "/v1/bus/publish", {
      body: publishBusMessageBody(req),
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    return parsePublishReceipt((await response.json()) as Record<string, unknown>);
  }

  // --------------- Phase 2: Subscriptions + lag ---------------

  async createBusSubscription(req: CreateBusSubscription): Promise<BusSubscription> {
    const response = await this.request("POST", "/v1/bus/subscriptions", {
      body: createBusSubscriptionBody(req),
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusSubscription((await response.json()) as Record<string, unknown>);
  }

  async listBusSubscriptions(
    filter: { topic?: string } = {},
  ): Promise<BusSubscription[]> {
    const params = new URLSearchParams();

    if (filter.topic) params.set("topic", filter.topic);
    const response = await this.request("GET", "/v1/bus/subscriptions", {
      params: params.toString() ? params : undefined,
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as { subscriptions?: Record<string, unknown>[] };
    return (body.subscriptions ?? []).map(parseBusSubscription);
  }

  async getBusSubscription(subId: string): Promise<BusSubscription> {
    const { namespace, tenant } = (await this.identity()).scope;
    const subscriptions = await this.listBusSubscriptions({ });
    const subscription = subscriptions.find(s => s.namespace === namespace && s.tenant === tenant && s.id === subId);
    if (!subscription) throw new HttpError(404, "Bus subscription not found");
    return subscription;
  }

  async deleteBusSubscription(subId: string
  ): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/v1/bus/subscriptions/${this.busSeg(subId)}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
  }

  async getBusSubscriptionLag(subId: string
  ): Promise<BusLag> {
    const response = await this.request(
      "GET",
      `/v1/bus/subscriptions/${this.busSeg(subId)}/lag`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusLag((await response.json()) as Record<string, unknown>);
  }

  // --------------- Phase 3: Schemas ---------------

  async registerBusSchema(req: RegisterBusSchema): Promise<BusSchema> {
    const response = await this.request("POST", "/v1/bus/schemas", {
      body: registerBusSchemaBody(req),
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusSchema((await response.json()) as Record<string, unknown>);
  }

  async listBusSchemas(
    filter: {
      subject?: string;
      latestOnly?: boolean;
    } = {},
  ): Promise<BusSchema[]> {
    const params = new URLSearchParams();

    if (filter.subject) params.set("subject", filter.subject);
    if (filter.latestOnly) params.set("latest_only", "true");
    const response = await this.request("GET", "/v1/bus/schemas", {
      params: params.toString() ? params : undefined,
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as { schemas?: Record<string, unknown>[] };
    return (body.schemas ?? []).map(parseBusSchema);
  }

  async getBusSchema(subject: string, version: number
  ): Promise<BusSchema> {
    const response = await this.request(
      "GET",
      `/v1/bus/schemas/${this.busSeg(subject)}/${version}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusSchema((await response.json()) as Record<string, unknown>);
  }

  async deleteBusSchema(subject: string, version: number
  ): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/v1/bus/schemas/${this.busSeg(subject)}/${version}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
  }

  // --------------- Phase 4: Agents + heartbeat ---------------

  async registerBusAgent(req: RegisterBusAgent): Promise<BusAgent> {
    const response = await this.request("POST", "/v1/bus/agents", {
      body: registerBusAgentBody(req),
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusAgent((await response.json()) as Record<string, unknown>);
  }

  async listBusAgents(): Promise<BusAgent[]> {
    const params = new URLSearchParams();

    const response = await this.request("GET", "/v1/bus/agents", {
      params: params.toString() ? params : undefined,
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as { agents?: Record<string, unknown>[] };
    return (body.agents ?? []).map(parseBusAgent);
  }

  async getBusAgent(agentId: string): Promise<BusAgent> {
    const response = await this.request(
      "GET",
      `/v1/bus/agents/${this.busSeg(agentId)}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusAgent((await response.json()) as Record<string, unknown>);
  }

  async deleteBusAgent(agentId: string): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/v1/bus/agents/${this.busSeg(agentId)}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
  }

  async heartbeatBusAgent(agentId: string
  ): Promise<BusAgent> {
    const response = await this.request(
      "PATCH",
      `/v1/bus/agents/${this.busSeg(agentId)}/heartbeat`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusAgent((await response.json()) as Record<string, unknown>);
  }

  /**
   * Set the operator admin state on an agent (active / suspended /
   * banned). Requires the standard `ManageAgent` permission. The
   * server returns 400 if `req.expiresAt` is set on anything other
   * than `"suspended"`.
   */
  async setBusAgentAdminState(agentId: string, req: SetBusAgentAdminState
  ): Promise<BusAgent> {
    const response = await this.request(
      "PUT",
      `/v1/bus/agents/${this.busSeg(agentId)}/admin-state`,
      { body: setBusAgentAdminStateBody(req) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusAgent((await response.json()) as Record<string, unknown>);
  }

  // --------------- Phase 5: Conversations ---------------

  async createBusConversation(req: CreateBusConversation): Promise<BusConversation> {
    const response = await this.request("POST", "/v1/bus/conversations", {
      body: createBusConversationBody(req),
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusConversation((await response.json()) as Record<string, unknown>);
  }

  async listBusConversations(
    filter: { state?: string; participant?: string } = {},
  ): Promise<BusConversation[]> {
    const params = new URLSearchParams();

    if (filter.state) params.set("state", filter.state);
    if (filter.participant) params.set("participant", filter.participant);
    const response = await this.request("GET", "/v1/bus/conversations", {
      params: params.toString() ? params : undefined,
    });
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as { conversations?: Record<string, unknown>[] };
    return (body.conversations ?? []).map(parseBusConversation);
  }

  async getBusConversation(conversationId: string
  ): Promise<BusConversation> {
    const response = await this.request(
      "GET",
      `/v1/bus/conversations/${this.busSeg(conversationId)}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusConversation((await response.json()) as Record<string, unknown>);
  }

  async deleteBusConversation(conversationId: string
  ): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/v1/bus/conversations/${this.busSeg(conversationId)}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
  }

  async transitionBusConversation(conversationId: string, targetState: string
  ): Promise<BusConversation> {
    const response = await this.request(
      "POST",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/transition`,
      { body: { target_state: targetState } },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusConversation((await response.json()) as Record<string, unknown>);
  }

  async appendBusConversationMessage(conversationId: string, req: AppendBusConversationMessage
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "POST",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/messages`,
      { body: appendBusConversationMessageBody(req) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  async replayBusConversationMessages(conversationId: string, options: { limit?: number; cursor?: string } = {}
  ): Promise<BusReplayResponse> {
    const params = new URLSearchParams();
    if (options.limit !== undefined) params.set("limit", String(options.limit));
    if (options.cursor) params.set("cursor", options.cursor);
    const response = await this.request(
      "GET",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/messages`,
      { params: params.toString() ? params : undefined },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusReplayResponse((await response.json()) as Record<string, unknown>);
  }

  // --------------- Phase 6a: Tool envelopes ---------------

  /**
   * Append a tool-call envelope.
   *
   * Returns a discriminated union: `kind === "produced"` when the
   * call landed on Kafka, `kind === "parked"` when the server
   * parked it under a Phase 6c HITL approval (driven by
   * `req.requireApproval`).
   */
  async postBusToolCall(conversationId: string, req: PostBusToolCall
  ): Promise<PostBusToolCallOutcome> {
    const response = await this.request(
      "POST",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/tool-calls`,
      { body: postBusToolCallBody(req) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as Record<string, unknown>;
    if (response.status === 202) {
      return { kind: "parked", receipt: parseBusApprovalParkedReceipt(body) };
    }
    return { kind: "produced", receipt: parseBusToolEnvelopeReceipt(body) };
  }

  async postBusToolResult(conversationId: string, req: PostBusToolResult
  ): Promise<BusToolEnvelopeReceipt> {
    const response = await this.request(
      "POST",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/tool-results`,
      { body: postBusToolResultBody(req) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusToolEnvelopeReceipt((await response.json()) as Record<string, unknown>);
  }

  async lookupBusToolResult(callId: string, params: BusToolResultLookupParams
  ): Promise<BusToolResultLookup> {
    const response = await this.request(
      "GET",
      `/v1/bus/tool-calls/${this.busSeg(callId)}/result`,
      { params: busToolResultLookupParams(params) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusToolResultLookup((await response.json()) as Record<string, unknown>);
  }

  // --------------- Phase 6b: Stream envelopes ---------------

  async postBusStreamChunk(conversationId: string, req: PostBusStreamChunk
  ): Promise<BusStreamEnvelopeReceipt> {
    const response = await this.request(
      "POST",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/stream-chunks`,
      { body: postBusStreamChunkBody(req) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusStreamEnvelopeReceipt((await response.json()) as Record<string, unknown>);
  }

  async postBusStreamEnd(conversationId: string, req: PostBusStreamEnd
  ): Promise<BusStreamEnvelopeReceipt> {
    const response = await this.request(
      "POST",
      `/v1/bus/conversations/${this.busSeg(conversationId)}/stream-end`,
      { body: postBusStreamEndBody(req) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusStreamEnvelopeReceipt((await response.json()) as Record<string, unknown>);
  }

  /**
   * Build the SSE consume URL for a stream. Plug it into your
   * preferred SSE client (`EventSource` in the browser, `eventsource`
   * package on the server, etc.). Path segments are encoded the
   * same way the Rust + Python SDKs encode them.
   */
  busStreamConsumeUrl(conversationId: string, streamId: string
  ): string {
    return (
      `${this.baseUrl}/v1/bus/streams/` +
      `` +
      `${this.busSeg(conversationId)}/${this.busSeg(streamId)}`
    );
  }

  /**
   * Consume a bus subscription via SSE
   * (`GET /v1/bus/subscribe/{subscriptionId}`). Yields one item per
   * Kafka record on the underlying topic. Server-side errors surface
   * as `kind: "error"`; SSE keep-alive comments surface as
   * `kind: "keepAlive"` so callers can use them as a liveness signal.
   *
   * When `reconnect` is set, a clean disconnect triggers exponential
   * backoff and a fresh subscribe call from `latest` — yielding a
   * `kind: "reconnected"` item so callers can resync state. Note that
   * resume from `latest` means messages produced during the disconnect
   * window are dropped; use Phase 2 durable subscriptions with manual
   * ack for lossless delivery.
   *
   * @example
   * ```typescript
   * for await (const item of client.consumeBusSubscription("agent-A", {
   *   topic: "agents.demo.events",
   *   from: "earliest",
   *   reconnect: {},  // 500ms initial, 30s cap, infinite retries
   * })) {
   *   if (item.kind === "message") console.log(item.message.offset);
   *   else if (item.kind === "reconnected") {
   *     console.warn(`reconnected after ${item.backoffMs}ms (attempt ${item.attempt})`);
   *   }
   * }
   * ```
   */
  async *consumeBusSubscription(
    subscriptionId: string,
    options: {
      topic: string;
      from?: "earliest" | "latest";
      reconnect?: ReconnectConfig;
    },
  ): AsyncGenerator<BusConsumeItem, void, undefined> {
    const path = `/v1/bus/subscribe/${this.busSeg(subscriptionId)}`;
    if (options.reconnect === undefined) {
      const params = new URLSearchParams();
      params.set("topic", options.topic);
      if (options.from !== undefined) params.set("from", options.from);
      for await (const env of this.connectBusSse(path, params)) {
        yield this.envelopeToConsumeItem(env);
      }
      return;
    }

    // Reconnect path: open the first stream with the caller's `from`,
    // resume from `latest` after every disconnect. Counter resets on
    // successful read so a long-stable connection isn't penalised
    // for a single later blip.
    const cfg = options.reconnect;
    const initialBackoffMs = cfg.initialBackoffMs ?? 500;
    const maxBackoffMs = cfg.maxBackoffMs ?? 30_000;
    const maxAttempts = cfg.maxAttempts;
    let attempt = 0;
    let firstOpen = true;
    while (true) {
      const params = new URLSearchParams();
      params.set("topic", options.topic);
      params.set("from", firstOpen ? options.from ?? "latest" : "latest");
      try {
        for await (const env of this.connectBusSse(path, params)) {
          attempt = 0;
          yield this.envelopeToConsumeItem(env);
        }
      } catch (err) {
        // Connection-level errors are the disconnect signal we're
        // meant to recover from; let them flow through to the sleep+
        // retry path. Anything else (parse error etc.) re-throws.
        if (err instanceof HttpError || err instanceof ConnectionError) {
          // expected — fall through to backoff
        } else {
          throw err;
        }
      }
      firstOpen = false;
      if (maxAttempts !== undefined && attempt >= maxAttempts) {
        return;
      }
      const backoffMs = reconnectBackoffMs(attempt, initialBackoffMs, maxBackoffMs);
      await new Promise((resolve) => setTimeout(resolve, backoffMs));
      attempt += 1;
      yield { kind: "reconnected", backoffMs, attempt };
    }
  }

  /**
   * Consume a typed stream via SSE
   * (`GET /v1/bus/streams/{conversationId}/{streamId}`).
   * The server filters records by `(envelope_kind, conversation_id,
   * stream_id)`, so this generator only emits chunks for the requested
   * stream id and closes after the terminal `kind: "end"`.
   *
   * @example
   * ```typescript
   * for await (const item of client.consumeBusStream("agents", "demo", "thread-1", "stream-42")) {
   *   if (item.kind === "chunk") process.stdout.write(JSON.stringify(item.chunk.body));
   *   else if (item.kind === "end") break;
   * }
   * ```
   */
  async *consumeBusStream(conversationId: string, streamId: string
  ): AsyncGenerator<BusStreamItem, void, undefined> {
    const path =
      `/v1/bus/streams/` +
      `${this.busSeg(conversationId)}/${this.busSeg(streamId)}`;
    for await (const env of this.connectBusSse(path)) {
      const item = this.envelopeToStreamItem(env);
      yield item;
      if (item.kind === "end") return;
    }
  }

  // --------------- Phase 6c: HITL approvals ---------------

  async listBusApprovals(filter: { status?: BusApprovalStatus; conversationId?: string } = {}
  ): Promise<BusApprovalView[]> {
    const params = new URLSearchParams();
    if (filter.status) params.set("status", filter.status);
    if (filter.conversationId) params.set("conversation_id", filter.conversationId);
    const response = await this.request(
      "GET",
      "/v1/bus/approvals",
      { params: params.toString() ? params : undefined },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    const body = (await response.json()) as { approvals?: Record<string, unknown>[] };
    return (body.approvals ?? []).map(parseBusApprovalView);
  }

  async getBusApproval(approvalId: string
  ): Promise<BusApprovalView> {
    const response = await this.request(
      "GET",
      `/v1/bus/approvals/${this.busSeg(approvalId)}`,
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusApprovalView((await response.json()) as Record<string, unknown>);
  }

  async approveBusApproval(approvalId: string, decision: BusApprovalDecision
  ): Promise<BusApprovalDecisionResponse> {
    const response = await this.request(
      "POST",
      `/v1/bus/approvals/${this.busSeg(approvalId)}/approve`,
      { body: busApprovalDecisionBody(decision) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusApprovalDecisionResponse((await response.json()) as Record<string, unknown>);
  }

  async rejectBusApproval(approvalId: string, decision: BusApprovalDecision
  ): Promise<BusApprovalDecisionResponse> {
    const response = await this.request(
      "POST",
      `/v1/bus/approvals/${this.busSeg(approvalId)}/reject`,
      { body: busApprovalDecisionBody(decision) },
    );
    if (!response.ok) await this.busThrowFromResponse(response);
    return parseBusApprovalDecisionResponse((await response.json()) as Record<string, unknown>);
  }

  // ===========================================================================
  // Worker Task Queues
  //
  // Lease protocol driven by external workers: poll a named queue for
  // tasks, execute them, and settle each one via complete/fail using the
  // lease token from the poll response. The `Worker` class in `worker.ts`
  // wraps these methods in a poll loop.
  // ===========================================================================

  /** Translate a queue/workflow error response into an `HttpError`.
   *  Both API surfaces use the `{ "error": "..." }` envelope. */
  private async taskThrowFromResponse(
    response: Response,
    context: string,
  ): Promise<never> {
    let payload: Record<string, unknown> = {};
    try {
      payload = (await response.json()) as Record<string, unknown>;
    } catch {
      /* fall through with empty payload */
    }
    const message =
      (payload.error as string | undefined) ??
      (payload.message as string | undefined) ??
      context;
    throw new HttpError(response.status, message);
  }

  /**
   * Poll a queue for tasks, leasing up to `maxTasks` of them.
   * Returned tasks carry the `leaseToken` required by heartbeat /
   * complete / fail.
   */
  async pollTasks(queue: string, options?: PollTasksOptions
  ): Promise<WorkerTask[]> {
    const response = await this.request(
      "POST",
      `/v1/queues/${encodeURIComponent(queue)}/poll`,
      { body: pollTasksBody(options) },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTaskListResponse(data);
    }
    return this.taskThrowFromResponse(response, "Failed to poll tasks");
  }

  /**
   * Enqueue a task on a queue.
   */
  async enqueueTask(queue: string, actionType: string, payload: unknown, options?: EnqueueTaskOptions
  ): Promise<WorkerTask> {
    const response = await this.request(
      "POST",
      `/v1/queues/${encodeURIComponent(queue)}/tasks`,
      { body: enqueueTaskBody(actionType, payload, options) },
    );

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkerTask(data);
    }
    return this.taskThrowFromResponse(response, "Failed to enqueue task");
  }

  /**
   * Extend the lease on a task while a handler is still working on it.
   */
  async heartbeatTask(taskId: string, leaseToken: string, extendSeconds?: number
  ): Promise<WorkerTask> {
    const response = await this.request(
      "POST",
      `/v1/queues/tasks/${encodeURIComponent(taskId)}/heartbeat`,
      { body: heartbeatTaskBody(leaseToken, extendSeconds) },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkerTask(data);
    }
    return this.taskThrowFromResponse(response, "Failed to heartbeat task");
  }

  /**
   * Settle a leased task as completed, recording `result`.
   */
  async completeTask(taskId: string, leaseToken: string, result: unknown
  ): Promise<WorkerTask> {
    const response = await this.request(
      "POST",
      `/v1/queues/tasks/${encodeURIComponent(taskId)}/complete`,
      { body: completeTaskBody(leaseToken, result) },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkerTask(data);
    }
    return this.taskThrowFromResponse(response, "Failed to complete task");
  }

  /**
   * Settle a leased task as failed. With `retryable: true` (the
   * default worker behaviour) the server redelivers while attempts
   * remain; with `retryable: false` the task fails terminally.
   */
  async failTask(taskId: string, leaseToken: string, error: string, retryable: boolean = true
  ): Promise<WorkerTask> {
    const response = await this.request(
      "POST",
      `/v1/queues/tasks/${encodeURIComponent(taskId)}/fail`,
      { body: failTaskBody(leaseToken, error, retryable) },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkerTask(data);
    }
    return this.taskThrowFromResponse(response, "Failed to fail task");
  }

  /**
   * Get a single task by ID. Returns `null` if not found.
   */
  async getTask(taskId: string
  ): Promise<WorkerTask | null> {
    const params = new URLSearchParams();

    const response = await this.request(
      "GET",
      `/v1/queues/tasks/${encodeURIComponent(taskId)}`,
      { params },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkerTask(data);
    } else if (response.status === 404) {
      return null;
    }
    return this.taskThrowFromResponse(response, "Failed to get task");
  }

  /**
   * List tasks on a queue, optionally filtered by status.
   */
  async listTasks(queue: string, status?: WorkerTaskStatus
  ): Promise<WorkerTask[]> {
    const params = new URLSearchParams();

    if (status !== undefined) params.set("status", status);
    const response = await this.request(
      "GET",
      `/v1/queues/${encodeURIComponent(queue)}/tasks`,
      { params },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTaskListResponse(data);
    }
    return this.taskThrowFromResponse(response, "Failed to list tasks");
  }

  // ===========================================================================
  // Workflow Executions
  //
  // Checkpoint-based durable workflows-as-code: the server persists
  // checkpoints and schedules continuation tasks on worker queues; workflow
  // logic runs on workers (see `WorkflowContext` in `workflows.ts`).
  // ===========================================================================

  /**
   * Start a workflow execution. Continuation tasks are routed through
   * `queue`; a `Worker` polling that queue with the workflow
   * registered drives the execution.
   */
  async startWorkflow(workflow: string, queue: string, input: unknown, options?: StartWorkflowOptions
  ): Promise<WorkflowExecution> {
    const response = await this.request("POST", "/v1/workflows/start", {
      body: startWorkflowBody(workflow, queue, input, options),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkflowExecution(data);
    }
    return this.taskThrowFromResponse(response, "Failed to start workflow");
  }

  /**
   * List workflow executions, optionally filtered by workflow name
   * and status.
   */
  async listWorkflowExecutions(options?: { workflow?: string; status?: WorkflowStatus; limit?: number }
  ): Promise<WorkflowExecution[]> {
    const params = new URLSearchParams();

    if (options?.workflow !== undefined) params.set("workflow", options.workflow);
    if (options?.status !== undefined) params.set("status", options.status);
    if (options?.limit !== undefined) params.set("limit", options.limit.toString());
    const response = await this.request("GET", "/v1/workflows/executions", {
      params,
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkflowExecutionListResponse(data);
    }
    return this.taskThrowFromResponse(
      response,
      "Failed to list workflow executions",
    );
  }

  /**
   * Get a workflow execution by ID. Returns `null` if not found.
   */
  async getWorkflowExecution(executionId: string
  ): Promise<WorkflowExecution | null> {
    const params = new URLSearchParams();

    const response = await this.request(
      "GET",
      `/v1/workflows/executions/${encodeURIComponent(executionId)}`,
      { params },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWorkflowExecution(data);
    } else if (response.status === 404) {
      return null;
    }
    return this.taskThrowFromResponse(
      response,
      "Failed to get workflow execution",
    );
  }

  /**
   * Deliver an external signal to a workflow execution. The payload
   * is returned by the awaiting `ctx.waitForSignal(name)` call (or
   * buffered until the workflow awaits it).
   */
  async signalWorkflow(executionId: string, signalName: string, payload?: unknown
  ): Promise<void> {
    const body: Record<string, unknown> = { };
    if (payload !== undefined) body.payload = payload;
    const response = await this.request(
      "POST",
      `/v1/workflows/executions/${encodeURIComponent(executionId)}/signal/${encodeURIComponent(signalName)}`,
      { body },
    );

    if (!response.ok) {
      await this.taskThrowFromResponse(response, "Failed to signal workflow");
    }
  }

  /**
   * Cancel a workflow execution.
   */
  async cancelWorkflow(executionId: string, reason?: string
  ): Promise<void> {
    const body: Record<string, unknown> = { };
    if (reason !== undefined) body.reason = reason;
    const response = await this.request(
      "POST",
      `/v1/workflows/executions/${encodeURIComponent(executionId)}/cancel`,
      { body },
    );

    if (!response.ok) {
      await this.taskThrowFromResponse(response, "Failed to cancel workflow");
    }
  }

  /**
   * Record a named checkpoint on a workflow execution. Idempotent by
   * name: replays return the originally-recorded data. Normally
   * called through `ctx.step(...)` rather than directly.
   */
  async recordWorkflowCheckpoint(executionId: string, name: string, data: unknown
  ): Promise<RecordCheckpointResponse> {
    const response = await this.request(
      "POST",
      `/v1/workflows/executions/${encodeURIComponent(executionId)}/checkpoints`,
      { body: {name, data } },
    );

    if (response.ok) {
      const body = (await response.json()) as Record<string, unknown>;
      return parseRecordCheckpointResponse(body);
    }
    return this.taskThrowFromResponse(response, "Failed to record checkpoint");
  }

  /**
   * Start a child workflow from a parent execution, idempotently
   * keyed by `checkpoint`. Returns the child execution ID (the
   * recorded one on replay). Normally called through
   * `ctx.startChild(...)` rather than directly.
   */
  async startChildWorkflow(executionId: string, checkpoint: string, workflow: string, input: unknown, options?: StartChildOptions
  ): Promise<string> {
    const body: Record<string, unknown> = {checkpoint, workflow, input
    };
    if (options?.queue !== undefined) body.queue = options.queue;
    if (options?.parentClosePolicy !== undefined) {
      body.parent_close_policy = options.parentClosePolicy;
    }
    const response = await this.request(
      "POST",
      `/v1/workflows/executions/${encodeURIComponent(executionId)}/children`,
      { body },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return data.child_execution_id as string;
    }
    return this.taskThrowFromResponse(response, "Failed to start child workflow");
  }

  /**
   * Get the ordered event history of an execution.
   */
  async getExecutionHistory(executionId: string
  ): Promise<ExecutionHistory> {
    const params = new URLSearchParams();

    const response = await this.request(
      "GET",
      `/v1/executions/${encodeURIComponent(executionId)}/history`,
      { params },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseExecutionHistory(data);
    }
    return this.taskThrowFromResponse(
      response,
      "Failed to get execution history",
    );
  }

  // ===========================================================================
  // A2A protocol surface
  //
  // Mirrors the Rust + Python SDKs method-for-method. Every authenticated
  // call sends `A2A-Version: 1.0`; the discovery call is intentionally
  // unauthenticated per spec.
  // ===========================================================================

  /** Translate an A2A error response into an `ApiError`. The A2A
   *  surface uses the same `{ "error": "..." }` envelope as the rest
   *  of the Acteon REST API. */
  private async a2aThrowFromResponse(response: Response): Promise<never> {
    let payload: Record<string, unknown> = {};
    try {
      payload = (await response.json()) as Record<string, unknown>;
    } catch {
      /* fall through with empty payload */
    }
    const message =
      (payload.error as string | undefined) ??
      (payload.message as string | undefined) ??
      `a2a error (status ${response.status})`;
    const retryable =
      response.status === 408 ||
      response.status === 425 ||
      response.status === 429 ||
      response.status >= 500;
    throw new ApiError(
      (payload.code as string | undefined) ?? "A2A",
      message,
      retryable,
    );
  }

  /** `POST /a2a/v1/message:send`. */
  async a2aSendMessage(message: Record<string, unknown>
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "POST",
      `/a2a/v1/message:send`,
      { body: { message }, extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  /** `GET /a2a/v1/tasks/{id}`. */
  async a2aGetTask(taskId: string
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "GET",
      `/a2a/v1/tasks/${a2aSegment(taskId)}`,
      { extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  /** `POST /a2a/v1/tasks/{id}:cancel`. The
   *  `:cancel` verb is part of the URL (spec §11) — the server
   *  splits it off in-handler. */
  async a2aCancelTask(taskId: string
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "POST",
      `/a2a/v1/tasks/${a2aSegment(taskId)}:cancel`,
      { extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  /** `POST .../v1/tasks/{id}/pushNotificationConfigs` — register or
   *  upsert a push-notification webhook for a Task. Use
   *  {@link makePushConfig} to build `config`. */
  async a2aSetPushConfig(taskId: string, config: Record<string, unknown>
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "POST",
      `/a2a/v1/tasks/${a2aSegment(taskId)}/pushNotificationConfigs`,
      { body: config, extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  /** `GET .../v1/tasks/{id}/pushNotificationConfigs` — list every
   *  config registered for the task. */
  async a2aListPushConfigs(taskId: string
  ): Promise<Record<string, unknown>[]> {
    const response = await this.request(
      "GET",
      `/a2a/v1/tasks/${a2aSegment(taskId)}/pushNotificationConfigs`,
      { extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>[];
  }

  /** `GET …/pushNotificationConfigs/{cfgId}` — read one config. */
  async a2aGetPushConfig(taskId: string, configId: string
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "GET",
      `/a2a/v1/tasks/${a2aSegment(taskId)}/pushNotificationConfigs/${a2aSegment(configId)}`,
      { extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  /** `DELETE …/pushNotificationConfigs/{cfgId}`. Throws an
   *  `ApiError` with HTTP 404 when the config doesn't exist — the
   *  server never silently no-ops. */
  async a2aDeletePushConfig(taskId: string, configId: string
  ): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/a2a/v1/tasks/${a2aSegment(taskId)}/pushNotificationConfigs/${a2aSegment(configId)}`,
      { extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
  }

  /** `GET /a2a/.well-known/agent.json` — the
   *  unauthenticated discovery endpoint. Issued **without** the
   *  Authorization header per A2A spec. */
  async a2aDiscoverAgent(
  ): Promise<Record<string, unknown>> {
    const response = await this.request(
      "GET",
      `/a2a/.well-known/agent.json`,
      { skipAuth: false },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    return (await response.json()) as Record<string, unknown>;
  }

  /** JSON-RPC `agent/getAuthenticatedExtendedCard` — authenticated
   *  discovery variant. Issued through the JSON-RPC envelope against
   *  `POST /a2a` (the A2A spec defines no REST
   *  counterpart). The returned card has
   *  `capabilities.extendedAgentCard = true`. */
  async a2aGetAuthenticatedExtendedCard(
  ): Promise<Record<string, unknown>> {
    const envelope = {
      jsonrpc: "2.0",
      id: 1,
      method: "agent/getAuthenticatedExtendedCard",
    };
    const response = await this.request(
      "POST",
      `/a2a`,
      { body: envelope, extraHeaders: { ...A2A_HEADERS } },
    );
    if (!response.ok) await this.a2aThrowFromResponse(response);
    const body = (await response.json()) as JsonRpcReply<Record<string, unknown>>;
    return unwrapJsonRpc(body, (code, message) => {
      throw new ApiError(code, message, false);
    });
  }
}
