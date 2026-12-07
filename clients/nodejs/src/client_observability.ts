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

import { ActeonClientPolicies } from "./client_policies.js";
import { permitHeaders, type PermitReference } from "./client_base.js";

export class ActeonClientObservability extends ActeonClientPolicies {
  // =========================================================================
  // Provider Health
  // =========================================================================

  /**
   * List health and metrics for all providers.
   */
  async listProviderHealth(): Promise<ListProviderHealthResponse> {
    const response = await this.request("GET", "/v1/providers/health");

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListProviderHealthResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list provider health");
    }
  }

  // =========================================================================
  // WASM Plugins
  // =========================================================================

  /**
   * List all registered WASM plugins.
   */
  async listPlugins(): Promise<ListPluginsResponse> {
    const response = await this.request("GET", "/v1/plugins");

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListPluginsResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list plugins");
    }
  }

  /**
   * Register a new WASM plugin.
   */
  async registerPlugin(req: RegisterPluginRequest): Promise<WasmPlugin> {
    const response = await this.request("POST", "/v1/plugins", {
      body: registerPluginRequestToApi(req),
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWasmPlugin(data);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        (data.message as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false
      );
    }
  }

  /**
   * Get details of a registered WASM plugin.
   */
  async getPlugin(name: string): Promise<WasmPlugin | null> {
    const response = await this.request("GET", `/v1/plugins/${name}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseWasmPlugin(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get plugin");
    }
  }

  /**
   * Unregister (delete) a WASM plugin.
   */
  async deletePlugin(name: string): Promise<void> {
    const response = await this.request("DELETE", `/v1/plugins/${name}`);

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Plugin not found: ${name}`);
    } else {
      throw new HttpError(response.status, "Failed to delete plugin");
    }
  }

  /**
   * Test-invoke a WASM plugin.
   */
  async invokePlugin(name: string, req: PluginInvocationRequest): Promise<PluginInvocationResponse> {
    const body: Record<string, unknown> = { input: req.input };
    if (req.function !== undefined) body.function = req.function;

    const response = await this.request("POST", `/v1/plugins/${name}/invoke`, { body });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parsePluginInvocationResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Plugin not found: ${name}`);
    } else {
      throw new HttpError(response.status, `Failed to invoke plugin: ${name}`);
    }
  }

  // =========================================================================
  // Compliance (SOC2/HIPAA)
  // =========================================================================

  /**
   * Get the current compliance configuration status.
   */
  async getComplianceStatus(): Promise<ComplianceStatus> {
    const response = await this.request("GET", "/v1/compliance/status");
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseComplianceStatus(data);
    }
    throw new HttpError(response.status, "Failed to get compliance status");
  }

  /**
   * Verify the integrity of the audit hash chain for a namespace/tenant pair.
   */
  async verifyAuditChain(req: VerifyHashChainRequest): Promise<HashChainVerification> {
    const body: Record<string, unknown> = {
    };
    if (req.from !== undefined) body.from = req.from;
    if (req.to !== undefined) body.to = req.to;

    const response = await this.request("POST", "/v1/audit/verify", { body });
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseHashChainVerification(data);
    }
    throw new HttpError(response.status, "Failed to verify audit chain");
  }

  // =========================================================================
  // Chains
  // =========================================================================

  /**
   * List chain executions filtered by optional status within the credential context.
   */
  async listChains(status?: string): Promise<ListChainsResponse> {
    const params = new URLSearchParams();

    if (status !== undefined) {
      params.set("status", status);
    }
    const response = await this.request("GET", "/v1/chains", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListChainsResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list chains");
    }
  }

  /**
   * Get full details of a chain execution including step results.
   */
  async getChain(chainId: string): Promise<ChainDetailResponse | null> {
    const params = new URLSearchParams();

    const response = await this.request("GET", `/v1/chains/${chainId}`, { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseChainDetailResponse(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get chain");
    }
  }

  /**
   * Cancel a running chain execution.
   */
  async cancelChain(chainId: string, reason?: string, cancelledBy?: string
  ): Promise<ChainDetailResponse> {
    const body: Record<string, unknown> = { };
    if (reason !== undefined) {
      body.reason = reason;
    }
    if (cancelledBy !== undefined) {
      body.cancelled_by = cancelledBy;
    }
    const response = await this.request("POST", `/v1/chains/${chainId}/cancel`, { body });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseChainDetailResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Chain not found: ${chainId}`);
    } else if (response.status === 409) {
      throw new HttpError(409, "Chain is not running");
    } else {
      throw new HttpError(response.status, "Failed to cancel chain");
    }
  }

  /**
   * Get the DAG representation for a running chain instance.
   */
  async getChainDag(chainId: string): Promise<DagResponse> {
    const params = new URLSearchParams();

    const response = await this.request("GET", `/v1/chains/${chainId}/dag`, { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseDagResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Chain not found: ${chainId}`);
    } else {
      throw new HttpError(response.status, "Failed to get chain DAG");
    }
  }

  /**
   * Get the DAG representation for a chain definition (config only).
   */
  async getChainDefinitionDag(name: string): Promise<DagResponse> {
    const response = await this.request("GET", `/v1/chains/definitions/${name}/dag`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseDagResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Chain definition not found: ${name}`);
    } else {
      throw new HttpError(response.status, "Failed to get chain definition DAG");
    }
  }

  /**
   * Get the retry history for a chain execution.
   */
  async getChainHistory(chainId: string): Promise<ChainHistoryResponse> {
    const params = new URLSearchParams();

    const response = await this.request("GET", `/v1/chains/${chainId}/history`, { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseChainHistoryResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Chain not found: ${chainId}`);
    } else {
      throw new HttpError(response.status, "Failed to get chain history");
    }
  }

  // =========================================================================
  // DLQ (Dead-Letter Queue)
  // =========================================================================

  /** Inspect a bounded page; follow nextCursor even when entries is empty. */
  async dlqEntries(options: ListDlqParams = {}): Promise<DlqPageResponse> {
    const params = new URLSearchParams();
    if (options.cursor !== undefined) params.set("cursor", options.cursor);
    params.set("limit", String(options.limit ?? 50));
    params.set("include_resolved", String(options.includeResolved ?? false));
    return parseDlqPage(await this.dlqResponse(await this.request("GET", "/v1/dlq/entries", { params })));
  }
  async dlqEntry(id: string): Promise<DlqRecord> {
    return parseDlqRecord(await this.dlqResponse(await this.request("GET", dlqEntryPath(id))));
  }
  /** Reuse requestId to recover a lost claim response. */
  async dlqClaim(id: string, request: DlqClaimRequest): Promise<DlqClaimResponse> {
    return parseDlqClaim(await this.dlqResponse(await this.request("POST", `${dlqEntryPath(id)}/claim`, {
      body: { request_id: request.requestId, lease_seconds: request.leaseSeconds ?? 60 },
    })));
  }
  /** Uses current dispatch admission. An uncertain attempt must be reconciled, never blindly resent. */
  async dlqReplay(id: string, claimToken: string, permits?: PermitReference[]): Promise<DlqRecord> {
    return parseDlqRecord(await this.dlqResponse(await this.request("POST", `${dlqEntryPath(id)}/replay`, {
      body: { claim_token: claimToken }, extraHeaders: permitHeaders(permits),
    })));
  }
  async dlqAcknowledge(id: string, request: DlqAcknowledgeRequest): Promise<DlqRecord> {
    return parseDlqRecord(await this.dlqResponse(await this.request("POST", `${dlqEntryPath(id)}/acknowledge`, {
      body: { claim_token: request.claimToken, receipt: request.receipt },
    })));
  }
  async dlqDiscard(id: string, request: DlqDiscardRequest): Promise<DlqRecord> {
    return parseDlqRecord(await this.dlqResponse(await this.request("POST", `${dlqEntryPath(id)}/discard`, {
      body: { claim_token: request.claimToken, reason: request.reason },
    })));
  }
  /** Records independent reconciliation evidence; never dispatches. */
  async dlqResolve(id: string, request: DlqResolveRequest): Promise<DlqRecord> {
    return parseDlqRecord(await this.dlqResponse(await this.request("POST", `${dlqEntryPath(id)}/resolve`, {
      body: { attempt_id: request.attemptId, resolution: request.resolution, evidence: request.evidence },
    })));
  }
  private async dlqResponse(response: Response): Promise<Record<string, unknown>> {
    if (!response.ok) throw new HttpError(response.status, await response.text());
    return await response.json() as Record<string, unknown>;
  }

  /**
   * Get dead-letter queue statistics.
   */
  async dlqStats(): Promise<DlqStatsResponse> {
    const response = await this.request("GET", "/v1/dlq/stats");

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseDlqStatsResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to get DLQ stats");
    }
  }

  /**
   * @deprecated Current servers return 410. Use dlqEntries and explicit recovery operations.
   */
  async dlqDrain(): Promise<DlqDrainResponse> {
    const response = await this.request("POST", "/v1/dlq/drain");

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseDlqDrainResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, "Dead-letter queue is not enabled");
    } else {
      throw new HttpError(response.status, "Failed to drain DLQ");
    }
  }

  // =========================================================================
  // Analytics
  // =========================================================================

  /**
   * Query analytics data.
   *
   * @param query - Analytics query parameters including the required metric.
   * @returns Analytics response with time-series buckets and/or top entries.
   */
  async queryAnalytics(query: AnalyticsQuery): Promise<AnalyticsResponse> {
    const params = analyticsQueryToParams(query);
    const response = await this.request("GET", "/v1/analytics", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseAnalyticsResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to query analytics");
    }
  }

  // =========================================================================
  // Rule Coverage
  // =========================================================================

  /**
   * Analyze rule coverage by querying the server's aggregation endpoint.
   *
   * The server groups audit records by (namespace, tenant, provider,
   * action_type, matched_rule) and cross-references the result with the
   * currently-loaded rule set. No raw audit records are transferred over
   * the wire.
   */
  async rulesCoverage(query?: CoverageQuery): Promise<CoverageReport> {
    const params = new URLSearchParams();

    if (query?.from) params.set("from", query.from);
    if (query?.to) params.set("to", query.to);

    const response = await this.request("GET", "/v1/rules/coverage", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseCoverageReport(data);
    } else {
      throw new HttpError(response.status, "Failed to get rule coverage");
    }
  }

  // =========================================================================
  // Subscribe (SSE)
  // =========================================================================

  /**
   * Subscribe to events for a specific entity via Server-Sent Events.
   *
   * Returns an `AsyncGenerator` that yields parsed SSE events.
   * The generator completes when the connection is closed.
   *
   * @param entityType - The entity type: "chain", "group", or "action".
   * @param entityId - The entity ID to subscribe to.
   * @param options - Optional includeHistory setting.
   *
   * @example
   * ```typescript
   * for await (const event of client.subscribe("chain", "chain-42")) {
   *   console.log(`${event.event}: ${JSON.stringify(event.data)}`);
   * }
   * ```
   */
  async *subscribe(
    entityType: string,
    entityId: string,
    options?: SubscribeOptions
  ): AsyncGenerator<SseEvent, void, undefined> {
    const params = new URLSearchParams();
    if (options?.includeHistory !== undefined) {
      params.set("include_history", options.includeHistory.toString());
    }

    yield* this.connectSse(`/v1/subscribe/${entityType}/${entityId}`, params);
  }

  // =========================================================================
  // Stream (SSE)
  // =========================================================================

  /**
   * Subscribe to the real-time event stream via Server-Sent Events.
   *
   * Returns an `AsyncGenerator` that yields parsed SSE events.
   * The generator completes when the connection is closed.
   *
   * @param options - Optional filters for actionType, outcome, eventType,
   *   chainId, groupId, actionId, and lastEventId for reconnection catch-up.
   *
   * @example
   * ```typescript
   * for await (const event of client.stream({ eventType: "action_dispatched" })) {
   *   console.log(`${event.event}: ${JSON.stringify(event.data)}`);
   * }
   * ```
   */
  async *stream(options?: StreamOptions): AsyncGenerator<SseEvent, void, undefined> {
    const params = new URLSearchParams();
    if (options?.actionType !== undefined) {
      params.set("action_type", options.actionType);
    }
    if (options?.outcome !== undefined) {
      params.set("outcome", options.outcome);
    }
    if (options?.eventType !== undefined) {
      params.set("event_type", options.eventType);
    }
    if (options?.chainId !== undefined) {
      params.set("chain_id", options.chainId);
    }
    if (options?.groupId !== undefined) {
      params.set("group_id", options.groupId);
    }
    if (options?.actionId !== undefined) {
      params.set("action_id", options.actionId);
    }

    const headers: Record<string, string> = {};
    if (options?.lastEventId !== undefined) {
      headers["Last-Event-ID"] = options.lastEventId;
    }

    yield* this.connectSse("/v1/stream", params, headers);
  }

}
