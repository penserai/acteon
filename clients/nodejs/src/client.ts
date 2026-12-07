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

import { ActeonClientBus } from "./client_bus.js";
import {
  dispatchError,
  permitHeaders,
  type ActeonClientOptions,
  type AgentServiceParentOptions,
  type DispatchOptions,
  type PermitReference,
} from "./client_base.js";

export type {
  ActeonClientOptions,
  AgentServiceParentOptions,
  DispatchOptions,
  PermitReference,
};

export class ActeonClient extends ActeonClientBus {

  /** Submit once. Persist the receipt in host state; preserve message ID on response loss. */
  async agentServiceSendMessage(agent: string, message: Record<string, unknown>, parent?: AgentServiceParentOptions): Promise<AgentServiceReceipt> {
    const { namespace, tenant } = (await this.identity()).scope;
    const parentHeaders = parent === undefined ? undefined : permitHeaders(parent.permits);
    if (parent !== undefined && (!parentHeaders || parent.permits.length === 0)) throw new Error("delegated agent service invocation requires permits");
    const response = await this.request("POST", agentServiceBase(agent) + "/message:send", { body: { message }, extraHeaders: { ...A2A_HEADERS, ...(parentHeaders ?? {}), ...(parent ? { [AGENT_EXECUTION_CONTEXT_HEADER]: agentExecutionContext(parent.executionContext) } : {}) }, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service response version missing or unsupported");
    const task = agentTask(await response.json(), namespace, tenant);
    return Object.freeze({ namespace, tenant, agent, taskId: task.id as string, sourceContext: agentSource(response.headers.get(AGENT_SOURCE_CONTEXT_HEADER)), task });
  }
  /** Invoke one exact governed agent through official A2A streaming. */
  async *agentServiceSendStreamingMessage(agent: string, message: Record<string, unknown>, parent?: AgentServiceParentOptions): AsyncGenerator<AgentServiceA2aFrame, void, undefined> {
    if (typeof message.messageId !== "string" || message.messageId.length === 0) throw new Error("streaming message requires messageId");
    const parentHeaders = parent === undefined ? undefined : permitHeaders(parent.permits);
    if (parent !== undefined && (!parentHeaders || parent.permits.length === 0)) throw new Error("delegated agent service invocation requires permits");
    const requestId = `stream:${message.messageId}`;
    yield* this.connectAgentA2aSse(
      agentServiceRpcBase(agent),
      { jsonrpc: "2.0", id: requestId, method: "SendStreamingMessage", params: { message } },
      requestId,
      { ...(parentHeaders ?? {}), ...(parent ? { [AGENT_EXECUTION_CONTEXT_HEADER]: agentExecutionContext(parent.executionContext) } : {}) },
      true,
    );
  }
  /** Subscribe to one retained governed Task through official A2A streaming. */
  async *agentServiceSubscribeTask(receipt: AgentServiceReceipt): AsyncGenerator<AgentServiceA2aFrame, void, undefined> {
    const requestId = `subscribe:${receipt.taskId}`;
    yield* this.connectAgentA2aSse(
      agentServiceRpcBase(receipt.agent),
      { jsonrpc: "2.0", id: requestId, method: "SubscribeToTask", params: { id: receipt.taskId } },
      requestId,
      { [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(receipt.sourceContext) },
      false,
    );
  }
  /** Request official A2A cancellation; nonterminal results retain pending finality metadata. */
  async agentServiceCancelTask(receipt: AgentServiceReceipt): Promise<Record<string, unknown>> {
    const requestId = `cancel:${receipt.taskId}`;
    const response = await this.request("POST", agentServiceRpcBase(receipt.agent), {
      body: { jsonrpc: "2.0", id: requestId, method: "CancelTask", params: { id: receipt.taskId } },
      extraHeaders: { ...A2A_HEADERS, [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(receipt.sourceContext) },
      redirect: "error",
    });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service A2A response version missing or unsupported");
    const value = await response.json() as unknown;
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid agent service A2A response");
    const rpc = value as Record<string, unknown>;
    if (rpc.jsonrpc !== "2.0" || rpc.id !== requestId) throw new Error("agent service A2A response request identity mismatch");
    if (rpc.error && typeof rpc.error === "object") {
      const error = rpc.error as Record<string, unknown>;
      throw new Error(`A2A error ${String(error.code ?? "A2A")}: ${String(error.message ?? "cancellation failed")}`);
    }
    if (!rpc.result || typeof rpc.result !== "object" || Array.isArray(rpc.result)) throw new Error("agent service A2A response has no object result");
    const task = rpc.result as Record<string, unknown>;
    if (task.id !== receipt.taskId || !task.status || typeof task.status !== "object" || Array.isArray(task.status)) throw new Error("agent service A2A cancellation task identity mismatch");
    return task;
  }
  /** List only Tasks visible to the current source through one exact governed agent. */
  async agentServiceListTasks(agent: string, options: AgentServiceListOptions = {}): Promise<AgentServiceTaskPage> {
    const { namespace, tenant } = (await this.identity()).scope;
    if (options.pageSize !== undefined && (!Number.isSafeInteger(options.pageSize) || options.pageSize < 1 || options.pageSize > 100)) throw new Error("pageSize must be between 1 and 100");
    if (options.historyLength !== undefined && (!Number.isSafeInteger(options.historyLength) || options.historyLength < 0 || options.historyLength > 2147483647)) throw new Error("historyLength must fit a signed 32-bit integer");
    if (options.pageToken !== undefined && options.pageToken.length > 8192) throw new Error("pageToken is too large");
    const source = options.source;
    if (source !== undefined && (source.namespace !== namespace || source.tenant !== tenant || source.agent !== agent)) throw new Error("agent service ListTasks receipt does not match the route");
    const params: Record<string, unknown> = {};
    if (options.contextId !== undefined) params.contextId = options.contextId;
    if (options.status !== undefined) params.status = options.status;
    if (options.pageSize !== undefined) params.pageSize = options.pageSize;
    if (options.pageToken !== undefined) params.pageToken = options.pageToken;
    if (options.historyLength !== undefined) params.historyLength = options.historyLength;
    if (options.statusTimestampAfter !== undefined) params.statusTimestampAfter = options.statusTimestampAfter;
    if (options.includeArtifacts === true) params.includeArtifacts = true;
    const requestId = `list:${agent}`;
    const response = await this.request("POST", agentServiceRpcBase(agent), {
      body: { jsonrpc: "2.0", id: requestId, method: "ListTasks", params },
      extraHeaders: { ...A2A_HEADERS, ...(source ? { [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(source.sourceContext) } : {}) },
      redirect: "error",
    });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service A2A response version missing or unsupported");
    const value = await response.json() as unknown;
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid agent service A2A response");
    const rpc = value as Record<string, unknown>;
    if (rpc.jsonrpc !== "2.0" || rpc.id !== requestId) throw new Error("agent service A2A response request identity mismatch");
    if (rpc.error && typeof rpc.error === "object") {
      const error = rpc.error as Record<string, unknown>;
      throw new Error(`A2A error ${String(error.code ?? "A2A")}: ${String(error.message ?? "list failed")}`);
    }
    return agentServiceTaskPage(rpc.result);
  }
  /** Create or update one official A2A push configuration under task authority. */
  async agentServiceCreatePushConfig(agent: string, taskId: string, config: AgentServicePushConfigInput, source?: AgentServiceReceipt): Promise<AgentServicePushConfig> {
    const params = this.agentServicePushInput(taskId, config);
    return agentServicePushConfig(await this.agentServicePushRpc(agent, taskId, "CreateTaskPushNotificationConfig", params, source), taskId, config.id);
  }
  /** Read one exact-agent push configuration, including management-only secrets. */
  async agentServiceGetPushConfig(agent: string, taskId: string, configId: string, source?: AgentServiceReceipt): Promise<AgentServicePushConfig> {
    return agentServicePushConfig(await this.agentServicePushRpc(agent, taskId, "GetTaskPushNotificationConfig", { taskId, id: configId }, source), taskId, configId);
  }
  /** List exact-agent push configurations under the original task authority. */
  async agentServiceListPushConfigs(agent: string, taskId: string, options: { readonly pageSize?: number; readonly pageToken?: string; readonly source?: AgentServiceReceipt } = {}): Promise<AgentServicePushConfigPage> {
    if (options.pageSize !== undefined && (!Number.isSafeInteger(options.pageSize) || options.pageSize < 1 || options.pageSize > 100)) throw new Error("pageSize must be between 1 and 100");
    if (options.pageToken !== undefined && options.pageToken.length > 8192) throw new Error("pageToken is too large");
    const params: Record<string, unknown> = { taskId };
    if (options.pageSize !== undefined) params.pageSize = options.pageSize;
    if (options.pageToken !== undefined) params.pageToken = options.pageToken;
    return agentServicePushConfigPage(await this.agentServicePushRpc(agent, taskId, "ListTaskPushNotificationConfigs", params, options.source), taskId);
  }
  /** Delete one exact-agent push configuration. Repeating deletion is safe. */
  async agentServiceDeletePushConfig(agent: string, taskId: string, configId: string, source?: AgentServiceReceipt): Promise<void> {
    const result = await this.agentServicePushRpc(agent, taskId, "DeleteTaskPushNotificationConfig", { taskId, id: configId }, source);
    if (Object.keys(result).length !== 0) throw new Error("agent service A2A delete result is invalid");
  }
  private agentServicePushInput(taskId: string, config: AgentServicePushConfigInput): Record<string, unknown> {
    if (!taskId || !config.url) throw new Error("taskId and push URL must not be empty");
    if (config.token !== undefined && config.token.length > 4096) throw new Error("push token is too large");
    if (config.token !== undefined && config.tokenRef !== undefined) throw new Error("push token and tokenRef are mutually exclusive");
    const params: Record<string, unknown> = { taskId, url: config.url };
    if (config.id !== undefined) params.id = config.id;
    if (config.token !== undefined) params.token = config.token;
    if (config.tokenRef !== undefined) params.tokenRef = config.tokenRef;
    if (config.authentication !== undefined) {
      const auth = config.authentication;
      if (!auth.scheme.trim() || auth.scheme.length > 256 || (auth.credentials !== undefined && auth.credentials.length > 4096) || (auth.credentials !== undefined && auth.credentialsRef !== undefined)) throw new Error("push authentication is invalid");
      params.authentication = { scheme: auth.scheme, ...(auth.credentials !== undefined ? { credentials: auth.credentials } : {}), ...(auth.credentialsRef !== undefined ? { credentialsRef: auth.credentialsRef } : {}) };
    }
    return params;
  }
  private async agentServicePushRpc(agent: string, taskId: string, method: string, params: Record<string, unknown>, source?: AgentServiceReceipt): Promise<Record<string, unknown>> {
    const { namespace, tenant } = (await this.identity()).scope;
    if (source !== undefined && (source.namespace !== namespace || source.tenant !== tenant || source.agent !== agent || source.taskId !== taskId)) throw new Error("agent service push receipt does not match the route or task");
    const requestId = `push:${method}:${taskId}`;
    const response = await this.request("POST", agentServiceRpcBase(agent), { body: { jsonrpc: "2.0", id: requestId, method, params }, extraHeaders: { ...A2A_HEADERS, ...(source ? { [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(source.sourceContext) } : {}) }, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service A2A response version missing or unsupported");
    const value = await response.json() as unknown;
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid agent service A2A response");
    const rpc = value as Record<string, unknown>;
    if (rpc.jsonrpc !== "2.0" || rpc.id !== requestId) throw new Error("agent service A2A response request identity mismatch");
    if (rpc.error && typeof rpc.error === "object") {
      const error = rpc.error as Record<string, unknown>;
      throw new Error(`A2A error ${String(error.code ?? "A2A")}: ${String(error.message ?? "push operation failed")}`);
    }
    if (!rpc.result || typeof rpc.result !== "object" || Array.isArray(rpc.result)) throw new Error("agent service A2A response has no object result");
    return rpc.result as Record<string, unknown>;
  }
  /** List current safe registry options. Descriptions are untrusted data. */
  async agentServiceDiscoverPeers(source: AgentServiceReceipt, skill: string): Promise<readonly AgentPeerSelectionOption[]> {
    if (!/^[A-Za-z0-9._-]{1,120}$/.test(skill) || skill === "*") throw new Error("invalid exact peer skill");
    const segment = (value: string) => {
      if (!value || value === "." || value === "..") throw new Error("invalid agent peer path segment");
      return encodeURIComponent(value);
    };
    const path = agentServiceBase(source.agent) + "/tasks/" + segment(source.taskId) + "/peers";
    const response = await this.request("GET", path, { params: new URLSearchParams({ skill }), extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent peer discovery response version missing or unsupported");
    return agentPeerOptions(await response.json(), skill);
  }
  /** Submit from an accepted source task. Authority remains in server state. */
  async agentServiceSendPeer(source: AgentServiceReceipt, target: string, skill: string, message: Record<string, unknown>): Promise<AgentPeerSendReceipt> {
    const segment = (value: string) => {
      if (!value || value === "." || value === "..") throw new Error("invalid agent peer path segment");
      return encodeURIComponent(value);
    };
    const response = await this.request("POST", agentServiceBase(source.agent) + "/tasks/" + segment(source.taskId) + "/peers/" + segment(target) + "/" + segment(skill) + "/message:send", { body: { message }, extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent peer response version missing or unsupported");
    return agentPeerReceipt(await response.json(), source.namespace, source.tenant);
  }
  /** Observe and journal one accepted remote task without resubmitting work. */
  async agentServiceRefreshPeer(source: AgentServiceReceipt, target: string, skill: string, peer: AgentPeerSendReceipt): Promise<AgentPeerSendReceipt> {
    const segment = (value: string) => {
      if (!value || value === "." || value === "..") throw new Error("invalid agent peer path segment");
      return encodeURIComponent(value);
    };
    if (!/^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(peer.submissionId)) throw new Error("invalid agent peer submission identity");
    const path = agentServiceBase(source.agent) + "/tasks/" + segment(source.taskId) + "/peers/" + segment(target) + "/" + segment(skill) + "/submissions/" + peer.submissionId + ":refresh";
    const response = await this.request("POST", path, { extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent peer response version missing or unsupported");
    const refreshed = agentPeerReceipt(await response.json(), source.namespace, source.tenant);
    if (refreshed.submissionId !== peer.submissionId) throw new Error("agent peer submission identity mismatch");
    const sameDisposition =
      (peer.status.state === "uncertain" && refreshed.status.state === "uncertain") ||
      (peer.status.state === "accepted" && refreshed.status.state === "accepted" && peer.status.task.id === refreshed.status.task.id) ||
      (peer.status.state === "rejected" && refreshed.status.state === "rejected" && peer.status.code === refreshed.status.code);
    if (!sameDisposition) throw new Error("agent peer refresh changed durable disposition");
    return refreshed;
  }
  /** Persist and deliver at most one remote cancellation; never retries an ambiguous result. */
  async agentServiceCancelPeer(source: AgentServiceReceipt, target: string, skill: string, peer: AgentPeerSendReceipt): Promise<AgentPeerCancelReceipt> {
    const segment = (value: string) => {
      if (!value || value === "." || value === "..") throw new Error("invalid agent peer path segment");
      return encodeURIComponent(value);
    };
    if (peer.status.state !== "accepted" || !/^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(peer.submissionId)) throw new Error("agent peer cancellation requires an accepted peer receipt");
    agentTask(peer.status.task, source.namespace, source.tenant);
    const path = agentServiceBase(source.agent) + "/tasks/" + segment(source.taskId) + "/peers/" + segment(target) + "/" + segment(skill) + "/submissions/" + peer.submissionId + ":cancel";
    const response = await this.request("POST", path, { extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent peer cancellation response version missing or unsupported");
    return agentPeerCancelReceipt(await response.json(), source.namespace, source.tenant, peer);
  }
  /** Deliver exactly one unbound user response to an accepted peer challenge. */
  async agentServiceContinuePeer(source: AgentServiceReceipt, target: string, skill: string, peer: AgentPeerSendReceipt, message: Record<string, unknown>): Promise<AgentPeerContinuationReceipt> {
    const segment = (value: string) => {
      if (!value || value === "." || value === "..") throw new Error("invalid agent peer path segment");
      return encodeURIComponent(value);
    };
    if (peer.status.state !== "accepted" || !/^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(peer.submissionId)) throw new Error("agent peer continuation requires an accepted peer receipt");
    agentTask(peer.status.task, source.namespace, source.tenant);
    assertUnboundPeerResponse(message);
    const path = agentServiceBase(source.agent) + "/tasks/" + segment(source.taskId) + "/peers/" + segment(target) + "/" + segment(skill) + "/submissions/" + peer.submissionId + "/message:send";
    const response = await this.request("POST", path, { body: { message }, extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent peer continuation response version missing or unsupported");
    return agentPeerContinuationReceipt(await response.json(), source.namespace, source.tenant, peer);
  }
  /** Resolve one exact remote authorization challenge; credentials stay at the target. */
  async agentServiceAuthorizePeer(source: AgentServiceReceipt, target: string, skill: string, peer: AgentPeerSendReceipt, challengeId: string): Promise<AgentPeerAuthorizationReceipt> {
    const segment = (value: string) => {
      if (!value || value === "." || value === "..") throw new Error("invalid agent peer path segment");
      return encodeURIComponent(value);
    };
    if (peer.status.state !== "accepted" || !/^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(peer.submissionId) || !challengeId || challengeId.length > 1024 || challengeId.trim() !== challengeId || challengeId === "*" || /\p{Cc}/u.test(challengeId)) throw new Error("agent peer authorization requires an accepted peer and challenge");
    agentTask(peer.status.task, source.namespace, source.tenant);
    const path = agentServiceBase(source.agent) + "/tasks/" + segment(source.taskId) + "/peers/" + segment(target) + "/" + segment(skill) + "/submissions/" + peer.submissionId + "/authorization:resolve";
    const response = await this.request("POST", path, { body: { challengeId }, extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent peer authorization response version missing or unsupported");
    return agentPeerAuthorizationReceipt(await response.json(), source.namespace, source.tenant, peer, challengeId);
  }
  /** Stop future starts for the original job; retry explicitly with the same receipt on response loss. */
  async agentServiceStopTask(receipt: AgentServiceReceipt): Promise<AgentServiceStopReceipt> {
    const taskId = receipt.taskId;
    if (!taskId || taskId === "." || taskId === "..") throw new Error("invalid agent service task ID");
    const response = await this.request("POST", agentServiceBase(receipt.agent) + "/tasks/" + encodeURIComponent(taskId) + "/stop", { extraHeaders: { ...A2A_HEADERS, [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(receipt.sourceContext) }, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service response version missing or unsupported");
    const value = await response.json() as { task?: unknown; future_starts_blocked?: unknown; cancellation_confirmed?: unknown; provider_abort?: unknown } | null;
    if (!value || value.future_starts_blocked !== true || typeof value.cancellation_confirmed !== "boolean") throw new Error("agent service stop acknowledgement missing or malformed");
    const providerAbort = agentProviderAbort(value.provider_abort);
    const task = agentTask(value.task, receipt.namespace, receipt.tenant, taskId);
    if (value.cancellation_confirmed && (task.status as { state?: unknown } | undefined)?.state !== "canceled") throw new Error("agent service stop acknowledgement missing or malformed");
    return Object.freeze({ task, futureStartsBlocked: true as const, cancellationConfirmed: value.cancellation_confirmed, ...(providerAbort ? { providerAbort } : {}) });
  }

  /** Observe one retained job; never starts work or changes global headers. */
  async agentServiceGetTask(receipt: AgentServiceReceipt): Promise<Record<string, unknown>> {
    const taskId = receipt.taskId;
    if (!taskId || taskId === "." || taskId === "..") throw new Error("invalid agent service task ID");
    const response = await this.request("GET", agentServiceBase(receipt.agent) + "/tasks/" + encodeURIComponent(taskId), { extraHeaders: { ...A2A_HEADERS, [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(receipt.sourceContext) }, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service response version missing or unsupported");
    return agentTask(await response.json(), receipt.namespace, receipt.tenant, taskId);
  }
  /** Continue the original retained task using its host-owned source context. */
  async agentServiceContinueTask(receipt: AgentServiceReceipt, message: Record<string, unknown>): Promise<Record<string, unknown>> {
    const taskId = receipt.taskId;
    if (!taskId || taskId === "." || taskId === "..") throw new Error("invalid agent service task ID");
    const response = await this.request("POST", agentServiceBase(receipt.agent) + "/tasks/" + encodeURIComponent(taskId) + "/message:send", { body: { message }, extraHeaders: { ...A2A_HEADERS, [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(receipt.sourceContext) }, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service response version missing or unsupported");
    return agentTask(await response.json(), receipt.namespace, receipt.tenant, taskId);
  }
  /** Open the configured authorization profile with an opaque verifier handle. */
  async agentServiceRequestAuthorization(agent: string, taskId: string, authorizationRequestId: string): Promise<Record<string, unknown>> {
    const { namespace, tenant } = (await this.identity()).scope;
    if (!taskId || taskId === "." || taskId === "..") throw new Error("invalid agent service task ID");
    const response = await this.request("POST", agentServiceBase(agent) + "/tasks/" + encodeURIComponent(taskId) + "/authorization:request", { body: { authorizationRequestId }, extraHeaders: A2A_HEADERS, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service response version missing or unsupported");
    return agentTask(await response.json(), namespace, tenant, taskId);
  }
  /** Resolve one challenge without sending credential material through Acteon. */
  async agentServiceResolveAuthorization(receipt: AgentServiceReceipt, challengeId: string): Promise<Record<string, unknown>> {
    const taskId = receipt.taskId;
    if (!taskId || taskId === "." || taskId === "..") throw new Error("invalid agent service task ID");
    const response = await this.request("POST", agentServiceBase(receipt.agent) + "/tasks/" + encodeURIComponent(taskId) + "/authorization:resolve", { body: { challengeId }, extraHeaders: { ...A2A_HEADERS, [AGENT_SOURCE_CONTEXT_HEADER]: agentSource(receipt.sourceContext) }, redirect: "error" });
    if (!response.ok) throw new HttpError(response.status, await response.text());
    if (response.headers.get("a2a-version") !== A2A_PROTOCOL_VERSION) throw new Error("agent service response version missing or unsupported");
    return agentTask(await response.json(), receipt.namespace, receipt.tenant, taskId);
  }

  /** Inspect only the routes and permits within current independent management policy. */
  async workforce(): Promise<WorkforceScopeView> {
    return await this.platformRequest("workforce_inspect", { query: { } }) as WorkforceScopeView;
  }
  async changeWorkforce(request: WorkforceChangeRequest): Promise<GovernanceChangeReceipt> {
    return await this.platformRequest("workforce_change", { body: request }) as GovernanceChangeReceipt;
  }

  async registryProjection(agentId: string, projection: RegistryProjection): Promise<GovernanceRegistryProjectionView> {
    const { namespace, tenant } = (await this.identity()).scope;
    const data = await this.platformRequest("governance_registry_projection", { path: { agent_id: agentId }, query: {projection } });
    return parseRegistryProjection(data, namespace, tenant, agentId, projection);
  }
  /** Send once; retain the same request and change ID for explicit recovery. */
  async mutateRegistry(request: GovernanceRegistryMutationRequest): Promise<GovernanceRegistryMutationReceipt> {
    const scope = (await this.identity()).scope;
    const sent = structuredClone(request);
    const data = await this.platformRequest("governance_mutate_registry", { body: sent });
    return parseRegistryMutationReceipt(data, sent, scope);
  }
  async governance(): Promise<GovernanceScopeView> {
    return await this.platformRequest("governance_inspect", { query: { } }) as GovernanceScopeView;
  }
  /** Read retained evidence under independent history management authority. */
  async providerExecutionHistory(executionId: string): Promise<ProviderExecutionHistory> {
    const data = await this.platformRequest("governance_provider_history", {
      path: { execution_id: executionId }, query: { },
    });
    return parseProviderExecutionHistory(data as ProviderExecutionHistoryWire);
  }
  async providerReconciliationCorrelation(executionId: string, ordinal: number): Promise<ProviderReconciliationCorrelation> {
    return await this.platformRequest("governance_reconciliation_correlation", {
      path: { execution_id: executionId, ordinal: String(ordinal) }, query: { },
    }) as ProviderReconciliationCorrelation;
  }
  /** Accept independently qualified finality; never automatically retries. */
  async acceptProviderReconciliation(executionId: string, ordinal: number, request: ProviderReconciliationRequest): Promise<ProviderHistoryReceipt> {
    const data = await this.platformRequest("governance_accept_reconciliation", {
      path: { execution_id: executionId, ordinal: String(ordinal) }, query: { }, body: request,
    });
    return parseProviderHistoryReceipt(data as ProviderExecutionHistoryWire["receipt"]);
  }
  async publishGovernancePermit(request: PublishGovernancePermitRequest): Promise<GovernanceChangeReceipt> {
    return await this.platformRequest("governance_publish_permit", { body: request }) as GovernanceChangeReceipt;
  }
  async publishFederationTrust(request: PublishFederationTrustRequest): Promise<GovernanceChangeReceipt> {
    return await this.platformRequest("governance_publish_federation_trust", { body: request }) as GovernanceChangeReceipt;
  }
  async revokeFederationTrust(request: RevokeFederationTrustRequest): Promise<GovernanceChangeReceipt> {
    return await this.platformRequest("governance_revoke_federation_trust", { body: request }) as GovernanceChangeReceipt;
  }
  /** List sanitized outbound delivery evidence under reconciliation authority. */
  async federationDeliveryEvidence(after?: string, limit?: number): Promise<FederationDeliveryEvidencePage> {
    const page = await this.platformRequest("governance_federation_delivery_evidence", {
      query: {...(after ? { after } : {}), ...(limit === undefined ? {} : { limit: String(limit) }) },
    }) as FederationDeliveryEvidencePage;
    if (!Array.isArray(page.deliveries) || page.deliveries.some((delivery) => !delivery.delivery_id || !delivery.parent_execution_id)) {
      throw new Error("federation delivery evidence identity mismatch");
    }
    return page;
  }
  /** Stop local recovery without claiming peer success or rejection. */
  async abandonFederationDelivery(deliveryId: string, request: AbandonFederationDeliveryRequest): Promise<FederationDeliveryEvidence> {
    return await this.platformRequest("governance_abandon_federation_delivery", {
      path: { delivery_id: deliveryId }, body: request,
    }) as FederationDeliveryEvidence;
  }
  /** Obtain immutable correlation for the currently ambiguous peer stage. */
  async federationFinalityCorrelation(deliveryId: string): Promise<FederationFinalityCorrelation> {
    return await this.platformRequest("governance_federation_finality_correlation", {
      path: { delivery_id: deliveryId }, query: { },
    }) as FederationFinalityCorrelation;
  }
  /** Accept qualified peer finality without sending or replaying the delivery. */
  async reconcileFederationDelivery(deliveryId: string, request: ReconcileFederationDeliveryRequest): Promise<FederationDeliveryEvidence> {
    return await this.platformRequest("governance_reconcile_federation_delivery", {
      path: { delivery_id: deliveryId }, body: request,
    }) as FederationDeliveryEvidence;
  }
  /** Authenticate as the configured peer and retain authority without starting execution. */
  async federationCapabilities(agent: string): Promise<SignedFederationCapabilityCard> {
    const card = await this.platformRequest("federation_capabilities", {
      path: {agent },
    }) as SignedFederationCapabilityCard;
    if (!card.payload || card.signature.length !== 128) {
      throw new Error("invalid signed federation capability card");
    }
    return card;
  }

  /** Authenticate as the configured peer and retain authority without starting execution. */
  async importFederationEnvelope(envelope: SignedFederationEnvelopeDeclaration): Promise<FederationImportReceipt> {
    const { namespace, tenant } = (await this.identity()).scope;
    const receipt = await this.platformRequest("federation_import_envelope", {
      path: { }, body: { envelope },
    }) as FederationImportReceipt;
    if (receipt.namespace !== namespace || receipt.tenant !== tenant || receipt.execution_started !== false) {
      throw new Error("federation import receipt identity or execution state mismatch");
    }
    return receipt;
  }
  /** Execute or replay one exact message under signed imported federation authority. */
  async invokeFederatedAgent(agent: string, invocation: SignedFederationInvocationDeclaration, message: Record<string, unknown>): Promise<Record<string, unknown>> {
    const { namespace, tenant } = (await this.identity()).scope;
    const task = await this.platformRequest("federation_invoke_agent", {
      path: {agent }, body: { invocation, message },
    }) as Record<string, unknown>;
    if (task.namespace !== namespace || task.tenant !== tenant || typeof task.id !== "string" || task.id.length === 0) {
      throw new Error("federated task receipt identity mismatch");
    }
    return task;
  }
  /** Submit one host-qualified cross-domain export from an accepted agent task. */
  async exportFederatedMessage(agent: string, taskId: string, profile: string, message: Record<string, unknown>): Promise<FederationExportReceipt> {
    return await this.federationExportRequest("federation_export_message", agent, taskId, profile, message);
  }
  /** Observe retained delivery evidence without issuing network traffic. */
  async observeFederatedExport(agent: string, taskId: string, profile: string, message: Record<string, unknown>): Promise<FederationExportReceipt> {
    return await this.federationExportRequest("federation_observe_export_message", agent, taskId, profile, message);
  }
  /** Explicitly replay the exact request through a qualified idempotent destination. */
  async replayFederatedExport(agent: string, taskId: string, profile: string, message: Record<string, unknown>): Promise<FederationExportReceipt> {
    return await this.federationExportRequest("federation_replay_export_message", agent, taskId, profile, message);
  }
  private async federationExportRequest(operation: "federation_export_message" | "federation_observe_export_message" | "federation_replay_export_message", agent: string, taskId: string, profile: string, message: Record<string, unknown>): Promise<FederationExportReceipt> {
    const receipt = await this.platformRequest(operation, {
      path: {agent, task_id: taskId, profile }, body: { message },
    }) as FederationExportReceipt;
    if (!receipt.attempt_id || !receipt.delivery_id || !["in_flight", "settled", "uncertain"].includes(receipt.attempt_status) || !receipt.delivery || typeof receipt.delivery.status !== "string") {
      throw new Error("federation export receipt identity mismatch");
    }
    return receipt;
  }
  async interveneGovernance(request: GovernanceInterventionRequest): Promise<GovernanceChangeReceipt> {
    return await this.platformRequest("governance_intervene", { body: request }) as GovernanceChangeReceipt;
  }

  // =========================================================================
  // Health
  // =========================================================================

  /** Check if the server is healthy. */
  async health(): Promise<boolean> {
    try {
      const response = await this.request("GET", "/health");
      return response.ok;
    } catch {
      return false;
    }
  }

  // =========================================================================
  // Signing key discovery (JWKS-style)
  // =========================================================================

  /**
   * Fetch the server's active signing keyring.
   *
   * Calls `GET /.well-known/acteon-signing-keys`, a public,
   * unauthenticated endpoint that publishes the public half of
   * every `(signer_id, kid)` pair the server will accept
   * signatures from. Useful for:
   *
   * - verifying dispatched actions independently without pinning
   *   public keys at deploy time
   * - detecting a rotation in progress — a signer with more than
   *   one entry means the operator is staging a rotation and the
   *   client should start sending the new `kid`
   *
   * Returns a response with an empty `keys` array when signing is
   * disabled on the server.
   *
   * @throws {HttpError} If the server returns a non-2xx status.
   */
  async fetchSigningKeys(): Promise<SigningKeysResponse> {
    const response = await this.request(
      "GET",
      "/.well-known/acteon-signing-keys",
    );
    if (!response.ok) {
      throw new HttpError(
        response.status,
        `Failed to fetch signing keys: ${response.status}`,
      );
    }
    // Wrap both JSON decode failures (proxy returns 200 OK with an
    // HTML body) and shape validation failures from
    // parseSigningKeysResponse in a typed ConnectionError so
    // callers see "malformed signing keys response" instead of a
    // raw SyntaxError.
    let data: Record<string, unknown>;
    try {
      data = (await response.json()) as Record<string, unknown>;
    } catch (e) {
      throw new ConnectionError(
        `malformed signing keys response: ${(e as Error).message}`,
      );
    }
    try {
      return parseSigningKeysResponse(data);
    } catch (e) {
      // parseSigningKeysResponse throws plain Errors with a
      // "malformed signing keys response:" prefix; rewrap as a
      // typed ConnectionError so `catch (e: ConnectionError)`
      // works on the caller side.
      throw new ConnectionError((e as Error).message);
    }
  }

  // =========================================================================
  // Action Dispatch
  // =========================================================================

  /**
   * Dispatch a single action.
   *
   * @param options.dryRun - When true, evaluates rules without executing the action.
   */
  async dispatch(
    action: Action,
    options?: DispatchOptions
  ): Promise<ActionOutcome> {
    const params =
      options?.dryRun ? new URLSearchParams({ dry_run: "true" }) : undefined;
    const response = await this.request("POST", "/v1/dispatch", {
      body: actionToRequest(action),
      params,
      extraHeaders: permitHeaders(options?.permits),
    });

    if (response.ok) {
      return parseActionOutcome((await response.json()) as Record<string, unknown>);
    } else {
      return dispatchError(response);
    }
  }

  /**
   * Dispatch a single action in dry-run mode.
   * Rules are evaluated but the action is not executed and no state is mutated.
   */
  async dispatchDryRun(action: Action): Promise<ActionOutcome> {
    return this.dispatch(action, { dryRun: true });
  }

  /**
   * Dispatch multiple actions in a single request.
   *
   * @param options.dryRun - When true, evaluates rules without executing any actions.
   */
  async dispatchBatch(
    actions: Action[],
    options?: DispatchOptions
  ): Promise<BatchResult[]> {
    const params =
      options?.dryRun ? new URLSearchParams({ dry_run: "true" }) : undefined;
    const response = await this.request("POST", "/v1/dispatch/batch", {
      body: actions.map(actionToRequest),
      params,
      extraHeaders: permitHeaders(options?.permits),
    });

    if (response.ok) {
      const data = (await response.json()) as unknown[];
      return data.map((item) => parseBatchResult(item as Record<string, unknown>));
    } else {
      return dispatchError(response);
    }
  }

  /**
   * Dispatch multiple actions in dry-run mode.
   * Rules are evaluated for each action but none are executed and no state is mutated.
   */
  async dispatchBatchDryRun(actions: Action[]): Promise<BatchResult[]> {
    return this.dispatchBatch(actions, { dryRun: true });
  }

  // =========================================================================
  // Rules Management
  // =========================================================================

  /**
   * List all loaded rules.
   */
  async listRules(): Promise<RuleInfo[]> {
    const response = await this.request("GET", "/v1/rules");

    if (response.ok) {
      return (await response.json()) as RuleInfo[];
    } else {
      throw new HttpError(response.status, "Failed to list rules");
    }
  }

  /**
   * Reload rules from the configured directory.
   */
  async reloadRules(): Promise<ReloadResult> {
    const response = await this.request("POST", "/v1/rules/reload");

    if (response.ok) {
      return (await response.json()) as ReloadResult;
    } else {
      throw new HttpError(response.status, "Failed to reload rules");
    }
  }

  /**
   * Enable or disable a specific rule.
   */
  async setRuleEnabled(ruleName: string, enabled: boolean): Promise<void> {
    const response = await this.request("PUT", `/v1/rules/${ruleName}/enabled`, {
      body: { enabled },
    });

    if (!response.ok) {
      throw new HttpError(response.status, "Failed to set rule enabled");
    }
  }

  /**
   * Evaluate rules against a test action without dispatching.
   *
   * This is the Rule Playground endpoint. It evaluates all matching rules
   * against the provided action parameters and returns a detailed trace
   * of each rule evaluation.
   */
  async evaluateRules(request: EvaluateRulesRequest): Promise<EvaluateRulesResponse> {
    const response = await this.request("POST", "/v1/rules/evaluate", {
      body: request,
    });

    if (response.ok) {
      return (await response.json()) as EvaluateRulesResponse;
    } else {
      throw new HttpError(response.status, "Failed to evaluate rules");
    }
  }

  // =========================================================================
  // Audit Trail
  // =========================================================================

  /**
   * Query audit records.
   */
  async queryAudit(query?: AuditQuery): Promise<AuditPage> {
    const params = query ? auditQueryToParams(query) : undefined;
    const response = await this.request("GET", "/v1/audit", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseAuditPage(data);
    } else {
      throw new HttpError(response.status, "Failed to query audit");
    }
  }

  /**
   * Get a specific audit record by action ID.
   */
  async getAuditRecord(actionId: string): Promise<AuditRecord | null> {
    const response = await this.request("GET", `/v1/audit/${actionId}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseAuditRecord(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get audit record");
    }
  }

  // =========================================================================
  // Audit Replay
  // =========================================================================

  /**
   * Replay a single action from the audit trail by its action ID.
   * The action is reconstructed from the stored payload and dispatched with a new ID.
   */
  async replayAction(actionId: string): Promise<ReplayResult> {
    const response = await this.request("POST", `/v1/audit/${actionId}/replay`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseReplayResult(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Audit record not found: ${actionId}`);
    } else if (response.status === 422) {
      throw new HttpError(422, "No stored payload available for replay");
    } else {
      throw new HttpError(response.status, "Failed to replay action");
    }
  }

  /**
   * Bulk replay actions from the audit trail matching the given query.
   */
  async replayAudit(query?: ReplayQuery): Promise<ReplaySummary> {
    const params = query ? replayQueryToParams(query) : undefined;
    const response = await this.request("POST", "/v1/audit/replay", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseReplaySummary(data);
    } else {
      throw new HttpError(response.status, "Failed to replay audit");
    }
  }

}
