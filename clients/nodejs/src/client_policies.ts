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

import { ActeonClientBase } from "./client_base.js";

export class ActeonClientPolicies extends ActeonClientBase {
  // =========================================================================
  // Events (State Machine Lifecycle)
  // =========================================================================

  /**
   * List events filtered by optional status within the credential context.
   */
  async listEvents(query: EventQuery): Promise<EventListResponse> {
    const params = eventQueryToParams(query);
    const response = await this.request("GET", "/v1/events", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseEventListResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list events");
    }
  }

  /**
   * Get the current state of an event by fingerprint.
   */
  async getEvent(fingerprint: string
  ): Promise<EventState | null> {
    const params = new URLSearchParams();

    const response = await this.request("GET", `/v1/events/${fingerprint}`, { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseEventState(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get event");
    }
  }

  /**
   * Transition an event to a new state.
   */
  async transitionEvent(fingerprint: string, toState: string
  ): Promise<TransitionResponse> {
    const response = await this.request("PUT", `/v1/events/${fingerprint}/transition`, {
      body: {to: toState },
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTransitionResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Event not found: ${fingerprint}`);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        (data.message as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false
      );
    }
  }

  // =========================================================================
  // Groups (Event Batching)
  // =========================================================================

  /**
   * List all active event groups.
   */
  async listGroups(): Promise<GroupListResponse> {
    const response = await this.request("GET", "/v1/groups");

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseGroupListResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list groups");
    }
  }

  /**
   * Get details of a specific group.
   */
  async getGroup(groupKey: string): Promise<GroupDetail | null> {
    const response = await this.request("GET", `/v1/groups/${groupKey}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseGroupDetail(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get group");
    }
  }

  /**
   * Force flush a group, triggering immediate notification.
   */
  async flushGroup(groupKey: string): Promise<FlushGroupResponse> {
    const response = await this.request("DELETE", `/v1/groups/${groupKey}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseFlushGroupResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Group not found: ${groupKey}`);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        (data.message as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false
      );
    }
  }

  // =========================================================================
  // Approvals (Human-in-the-Loop)
  // =========================================================================

  /**
   * Approve a pending action by ID in the authenticated credential context.
   * Requires an authenticated operator or admin credential.
   */
  async approve(id: string): Promise<ApprovalActionResponse> {
    const response = await this.request("POST", `/v1/approvals/${id}/approve`, {});

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseApprovalActionResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, "Approval not found or expired");
    } else if (response.status === 410) {
      throw new HttpError(410, "Approval already decided");
    } else {
      throw new HttpError(response.status, "Failed to approve");
    }
  }

  /**
   * Reject a pending action by ID in the authenticated credential context.
   * Requires an authenticated operator or admin credential.
   */
  async reject(id: string): Promise<ApprovalActionResponse> {
    const response = await this.request("POST", `/v1/approvals/${id}/reject`, {});

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseApprovalActionResponse(data);
    } else if (response.status === 404) {
      throw new HttpError(404, "Approval not found or expired");
    } else if (response.status === 410) {
      throw new HttpError(410, "Approval already decided");
    } else {
      throw new HttpError(response.status, "Failed to reject");
    }
  }

  /**
   * Get the status of an approval by ID in the authenticated credential context.
   * Returns null if not found or expired.
   */
  async getApproval(id: string): Promise<ApprovalStatus | null> {
    const response = await this.request("GET", `/v1/approvals/${id}`, {});

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseApprovalStatus(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get approval");
    }
  }

  /**
   * List pending approvals within the credential context.
   * Requires authentication.
   */
  async listApprovals(): Promise<ApprovalListResponse> {
    const params = new URLSearchParams();

    const response = await this.request("GET", "/v1/approvals", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseApprovalListResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list approvals");
    }
  }

  // =========================================================================
  // Recurring Actions
  // =========================================================================

  /**
   * Create a recurring action.
   */
  async createRecurring(recurring: CreateRecurringAction): Promise<CreateRecurringResponse> {
    const response = await this.request("POST", "/v1/recurring", {
      body: createRecurringActionToRequest(recurring),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseCreateRecurringResponse(data);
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
   * List recurring actions.
   */
  async listRecurring(filter?: RecurringFilter): Promise<ListRecurringResponse> {
    const params = filter ? recurringFilterToParams(filter) : undefined;
    const response = await this.request("GET", "/v1/recurring", { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListRecurringResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list recurring actions");
    }
  }

  /**
   * Get details of a specific recurring action.
   */
  async getRecurring(recurringId: string): Promise<RecurringDetail | null> {
    const params = new URLSearchParams();

    const response = await this.request("GET", `/v1/recurring/${recurringId}`, { params });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRecurringDetail(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get recurring action");
    }
  }

  /**
   * Update a recurring action.
   */
  async updateRecurring(recurringId: string, update: UpdateRecurringAction): Promise<RecurringDetail> {
    const response = await this.request("PUT", `/v1/recurring/${recurringId}`, {
      body: updateRecurringActionToRequest(update),
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRecurringDetail(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Recurring action not found: ${recurringId}`);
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
   * Delete a recurring action.
   */
  async deleteRecurring(recurringId: string): Promise<void> {
    const params = new URLSearchParams();

    const response = await this.request("DELETE", `/v1/recurring/${recurringId}`, { params });

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Recurring action not found: ${recurringId}`);
    } else {
      throw new HttpError(response.status, "Failed to delete recurring action");
    }
  }

  /**
   * Pause a recurring action.
   */
  async pauseRecurring(recurringId: string): Promise<RecurringDetail> {
    const response = await this.request("POST", `/v1/recurring/${recurringId}/pause`, {
      body: { },
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRecurringDetail(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Recurring action not found: ${recurringId}`);
    } else if (response.status === 409) {
      throw new HttpError(409, "Recurring action is already paused");
    } else {
      throw new HttpError(response.status, "Failed to pause recurring action");
    }
  }

  /**
   * Resume a paused recurring action.
   */
  async resumeRecurring(recurringId: string): Promise<RecurringDetail> {
    const response = await this.request("POST", `/v1/recurring/${recurringId}/resume`, {
      body: { },
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRecurringDetail(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Recurring action not found: ${recurringId}`);
    } else if (response.status === 409) {
      throw new HttpError(409, "Recurring action is already active");
    } else {
      throw new HttpError(response.status, "Failed to resume recurring action");
    }
  }

  // =========================================================================
  // Swarm runs
  // =========================================================================

  /**
   * List swarm runs tracked by the server-side registry.
   */
  async listSwarmRuns(filter?: SwarmRunFilter): Promise<ListSwarmRunsResponse> {
    const params = filter ? swarmRunFilterToParams(filter) : undefined;
    const response = await this.request("GET", "/v1/swarm/runs", { params });
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListSwarmRunsResponse(data);
    }
    throw new HttpError(response.status, "Failed to list swarm runs");
  }

  /**
   * Fetch a single swarm run snapshot. Returns `null` if unknown.
   */
  async getSwarmRun(runId: string): Promise<SwarmRunSnapshot | null> {
    // Encode so a maliciously crafted runId containing '/', '?', or '#'
    // can't escape the path segment into query/fragment territory.
    const encoded = encodeURIComponent(runId);
    const response = await this.request("GET", `/v1/swarm/runs/${encoded}`);
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseSwarmRunSnapshot(data);
    }
    if (response.status === 404) {
      return null;
    }
    throw new HttpError(response.status, "Failed to fetch swarm run");
  }

  /**
   * Request cancellation of an inflight swarm run.
   */
  async cancelSwarmRun(runId: string): Promise<SwarmRunSnapshot | null> {
    const encoded = encodeURIComponent(runId);
    const response = await this.request("POST", `/v1/swarm/runs/${encoded}/cancel`);
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseSwarmRunSnapshot(data);
    }
    if (response.status === 404) {
      return null;
    }
    throw new HttpError(response.status, "Failed to cancel swarm run");
  }

  // =========================================================================
  // Quotas
  // =========================================================================

  /**
   * Create a quota policy.
   */
  async createQuota(req: CreateQuotaRequest): Promise<QuotaPolicy> {
    const response = await this.request("POST", "/v1/quotas", {
      body: createQuotaRequestToApi(req),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseQuotaPolicy(data);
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
   * Fetch one bounded quota page within the credential context.
   * Follow nextCursor even on empty pages, preserving filters and page options.
   * Provider scope: Pass ``"generic"`` for ``provider`` to match
   * only policies without a provider scope, or a provider name
   * (e.g. ``"slack"``) to match only per-provider policies.
   */
  async listQuotas(provider?: string, principal?: string, page: { limit?: number; offset?: number; cursor?: string } = {}
  ): Promise<ListQuotasResponse> {
    const params = new URLSearchParams();
    if (page.limit !== undefined) params.set("limit", String(page.limit));
    if (page.offset !== undefined) params.set("offset", String(page.offset));
    if (page.cursor !== undefined) params.set("cursor", page.cursor);

    if (provider !== undefined) params.set("provider", provider);
    if (principal !== undefined) params.set("principal", principal);
    const response = await this.request("GET", "/v1/quotas", { params: params.toString() ? params : undefined });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListQuotasResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list quotas");
    }
  }

  /**
   * Get a single quota policy by ID.
   */
  async getQuota(quotaId: string): Promise<QuotaPolicy | null> {
    const response = await this.request("GET", `/v1/quotas/${quotaId}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseQuotaPolicy(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get quota");
    }
  }

  /**
   * Update a quota policy.
   */
  async updateQuota(quotaId: string, update: UpdateQuotaRequest): Promise<QuotaPolicy> {
    const response = await this.request("PUT", `/v1/quotas/${quotaId}`, {
      body: updateQuotaRequestToApi(update),
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseQuotaPolicy(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Quota not found: ${quotaId}`);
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
   * Delete a quota policy.
   */
  async deleteQuota(quotaId: string): Promise<void> {
    const params = new URLSearchParams();

    const response = await this.request("DELETE", `/v1/quotas/${quotaId}`, { params });

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Quota not found: ${quotaId}`);
    } else {
      throw new HttpError(response.status, "Failed to delete quota");
    }
  }

  /**
   * Get current usage statistics for a quota policy.
   */
  async getQuotaUsage(quotaId: string): Promise<QuotaUsage> {
    const response = await this.request("GET", `/v1/quotas/${quotaId}/usage`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseQuotaUsage(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Quota not found: ${quotaId}`);
    } else {
      throw new HttpError(response.status, "Failed to get quota usage");
    }
  }

  // =========================================================================
  // Silences
  // =========================================================================

  /**
   * Create a silence. Supply either `endsAt` or `durationSeconds`.
   */
  async createSilence(req: CreateSilenceRequest): Promise<Silence> {
    const response = await this.request("POST", "/v1/silences", {
      body: createSilenceRequestToApi(req),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseSilence(data);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        ((data.message ?? data.error) as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false
      );
    }
  }

  /**
   * List silences, filtered within the credential context by or expiry.
   */
  async listSilences(includeExpired = false
  ): Promise<ListSilencesResponse> {
    const params = new URLSearchParams();

    if (includeExpired) params.set("include_expired", "true");
    const response = await this.request("GET", "/v1/silences", {
      params: params.toString() ? params : undefined,
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListSilencesResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list silences");
    }
  }

  /**
   * Fetch a single silence by ID. Returns `null` if not found.
   */
  async getSilence(silenceId: string): Promise<Silence | null> {
    const response = await this.request(
      "GET",
      `/v1/silences/${encodeURIComponent(silenceId)}`,
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseSilence(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get silence");
    }
  }

  /**
   * Extend a silence or edit its comment. Matchers are immutable —
   * to change them, expire the silence and create a new one.
   */
  async updateSilence(
    silenceId: string,
    update: UpdateSilenceRequest,
  ): Promise<Silence> {
    const response = await this.request(
      "PUT",
      `/v1/silences/${encodeURIComponent(silenceId)}`,
      { body: updateSilenceRequestToApi(update) },
    );

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseSilence(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Silence not found: ${silenceId}`);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        ((data.message ?? data.error) as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false
      );
    }
  }

  /**
   * Expire a silence immediately. Soft-expires by setting
   * `endsAt = now`; the record stays queryable for audit purposes.
   */
  async deleteSilence(silenceId: string): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/v1/silences/${encodeURIComponent(silenceId)}`,
    );

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Silence not found: ${silenceId}`);
    } else {
      throw new HttpError(response.status, "Failed to delete silence");
    }
  }

  // =========================================================================
  // Time Intervals
  // =========================================================================

  async createTimeInterval(
    req: CreateTimeIntervalRequest,
  ): Promise<TimeInterval> {
    const response = await this.request("POST", "/v1/time-intervals", {
      body: createTimeIntervalRequestToApi(req),
    });
    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTimeInterval(data);
    }
    const data = (await response.json()) as Record<string, unknown>;
    throw new ApiError(
      (data.code as string) ?? "UNKNOWN",
      ((data.message ?? data.error) as string) ?? "Unknown error",
      (data.retryable as boolean) ?? false,
    );
  }

  async listTimeIntervals(
  ): Promise<ListTimeIntervalsResponse> {
    const params = new URLSearchParams();

    const response = await this.request("GET", "/v1/time-intervals", {
      params: params.toString() ? params : undefined,
    });
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListTimeIntervalsResponse(data);
    }
    throw new HttpError(response.status, "Failed to list time intervals");
  }

  async getTimeInterval(name: string
  ): Promise<TimeInterval | null> {
    const response = await this.request(
      "GET",
      `/v1/time-intervals/${encodeURIComponent(name)}`,
    );
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTimeInterval(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get time interval");
    }
  }

  async updateTimeInterval(name: string, update: UpdateTimeIntervalRequest
  ): Promise<TimeInterval> {
    const response = await this.request(
      "PUT",
      `/v1/time-intervals/${encodeURIComponent(name)}`,
      { body: updateTimeIntervalRequestToApi(update) },
    );
    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTimeInterval(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Time interval not found: ${name}`);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        ((data.message ?? data.error) as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false,
      );
    }
  }

  async deleteTimeInterval(name: string
  ): Promise<void> {
    const response = await this.request(
      "DELETE",
      `/v1/time-intervals/${encodeURIComponent(name)}`,
    );
    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Time interval not found: ${name}`);
    } else {
      throw new HttpError(response.status, "Failed to delete time interval");
    }
  }

  // =========================================================================
  // Retention Policies
  // =========================================================================

  /**
   * Create a retention policy.
   */
  async createRetention(req: CreateRetentionRequest): Promise<RetentionPolicy> {
    const response = await this.request("POST", "/v1/retention", {
      body: createRetentionRequestToApi(req),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRetentionPolicy(data);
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
   * Fetch one bounded page. Follow nextCursor even when policies is empty; keep limit and offset unchanged.
   */
  async listRetention(limit?: number, offset?: number, cursor?: string): Promise<ListRetentionResponse> {
    const params = new URLSearchParams();
    if (cursor !== undefined) params.set("cursor", cursor);

    if (limit !== undefined) params.set("limit", limit.toString());
    if (offset !== undefined) params.set("offset", offset.toString());
    const response = await this.request("GET", "/v1/retention", { params: params.toString() ? params : undefined });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListRetentionResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list retention policies");
    }
  }

  /**
   * Get a single retention policy by ID.
   */
  async getRetention(retentionId: string): Promise<RetentionPolicy | null> {
    const response = await this.request("GET", `/v1/retention/${retentionId}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRetentionPolicy(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get retention policy");
    }
  }

  /**
   * Update a retention policy.
   */
  async updateRetention(retentionId: string, update: UpdateRetentionRequest): Promise<RetentionPolicy> {
    const response = await this.request("PUT", `/v1/retention/${retentionId}`, {
      body: updateRetentionRequestToApi(update),
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRetentionPolicy(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Retention policy not found: ${retentionId}`);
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
   * Delete a retention policy.
   */
  async deleteRetention(retentionId: string): Promise<void> {
    const response = await this.request("DELETE", `/v1/retention/${retentionId}`);

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Retention policy not found: ${retentionId}`);
    } else {
      throw new HttpError(response.status, "Failed to delete retention policy");
    }
  }

  // =========================================================================
  // Payload Templates
  // =========================================================================

  /**
   * Create a payload template.
   */
  async createTemplate(req: CreateTemplateRequest): Promise<TemplateInfo> {
    const response = await this.request("POST", "/v1/templates", {
      body: createTemplateRequestToApi(req),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTemplateInfo(data);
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
   * List payload templates.
   */
  async listTemplates(page: { limit?: number; offset?: number; cursor?: string } = {}): Promise<ListTemplatesResponse> {
    const params = new URLSearchParams();
    if (page.limit !== undefined) params.set("limit", String(page.limit));
    if (page.offset !== undefined) params.set("offset", String(page.offset));
    if (page.cursor !== undefined) params.set("cursor", page.cursor);

    const response = await this.request("GET", "/v1/templates", { params: params.toString() ? params : undefined });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListTemplatesResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list templates");
    }
  }

  /**
   * Get a single template by ID.
   */
  async getTemplate(templateId: string): Promise<TemplateInfo | null> {
    const response = await this.request("GET", `/v1/templates/${templateId}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTemplateInfo(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get template");
    }
  }

  /**
   * Update a payload template.
   */
  async updateTemplate(templateId: string, update: UpdateTemplateRequest): Promise<TemplateInfo> {
    const response = await this.request("PUT", `/v1/templates/${templateId}`, {
      body: updateTemplateRequestToApi(update),
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTemplateInfo(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Template not found: ${templateId}`);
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
   * Delete a payload template.
   */
  async deleteTemplate(templateId: string): Promise<void> {
    const response = await this.request("DELETE", `/v1/templates/${templateId}`);

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Template not found: ${templateId}`);
    } else {
      throw new HttpError(response.status, "Failed to delete template");
    }
  }

  /**
   * Create a template profile.
   */
  async createProfile(req: CreateProfileRequest): Promise<TemplateProfileInfo> {
    const response = await this.request("POST", "/v1/templates/profiles", {
      body: createProfileRequestToApi(req),
    });

    if (response.status === 201) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTemplateProfileInfo(data);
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
   * List template profiles.
   */
  async listProfiles(page: { limit?: number; offset?: number; cursor?: string } = {}): Promise<ListProfilesResponse> {
    const params = new URLSearchParams();
    if (page.limit !== undefined) params.set("limit", String(page.limit));
    if (page.offset !== undefined) params.set("offset", String(page.offset));
    if (page.cursor !== undefined) params.set("cursor", page.cursor);

    const response = await this.request("GET", "/v1/templates/profiles", { params: params.toString() ? params : undefined });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseListProfilesResponse(data);
    } else {
      throw new HttpError(response.status, "Failed to list profiles");
    }
  }

  /**
   * Get a single template profile by ID.
   */
  async getProfile(profileId: string): Promise<TemplateProfileInfo | null> {
    const response = await this.request("GET", `/v1/templates/profiles/${profileId}`);

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTemplateProfileInfo(data);
    } else if (response.status === 404) {
      return null;
    } else {
      throw new HttpError(response.status, "Failed to get profile");
    }
  }

  /**
   * Update a template profile.
   */
  async updateProfile(profileId: string, update: UpdateProfileRequest): Promise<TemplateProfileInfo> {
    const response = await this.request("PUT", `/v1/templates/profiles/${profileId}`, {
      body: updateProfileRequestToApi(update),
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseTemplateProfileInfo(data);
    } else if (response.status === 404) {
      throw new HttpError(404, `Profile not found: ${profileId}`);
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
   * Delete a template profile.
   */
  async deleteProfile(profileId: string): Promise<void> {
    const response = await this.request("DELETE", `/v1/templates/profiles/${profileId}`);

    if (response.status === 204) {
      return;
    } else if (response.status === 404) {
      throw new HttpError(404, `Profile not found: ${profileId}`);
    } else {
      throw new HttpError(response.status, "Failed to delete profile");
    }
  }

  /**
   * Render a template profile with payload data.
   */
  async renderPreview(req: RenderPreviewRequest): Promise<RenderPreviewResponse> {
    const response = await this.request("POST", "/v1/templates/render", {
      body: req,
    });

    if (response.ok) {
      const data = (await response.json()) as Record<string, unknown>;
      return parseRenderPreviewResponse(data);
    } else {
      const data = (await response.json()) as Record<string, unknown>;
      throw new ApiError(
        (data.code as string) ?? "UNKNOWN",
        (data.message as string) ?? "Unknown error",
        (data.retryable as boolean) ?? false
      );
    }
  }

}
