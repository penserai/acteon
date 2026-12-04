import { parseDlqEntry, type DlqEntry } from "./models.js";

export type DlqStatus = "available" | "claimed" | "replaying" | "replayed" | "acknowledged" | "discarded";
export interface DlqRecord extends DlqEntry {
  id: string;
  status: DlqStatus;
  failedProvider: string | null;
  claimOwner: string | null;
  attemptId: string | null;
  claimExpiresAt: number | null;
  replayStartedAt: number | null;
  completedAt: number | null;
  resolvedBy: string | null;
  resolution: string | null;
  payloadUnavailable: boolean;
  receiptUnavailable: boolean;
  /** Original server action, including ownership and signature, in wire format. */
  action?: Record<string, unknown>;
  /** Recorded dispatch response; HTTP 200 here does not imply provider success. */
  replayOutcome?: { http_status: number; body: unknown };
}
export interface DlqPageResponse { entries: DlqRecord[]; nextCursor: string | null; examined: number }
export interface DlqClaimResponse { entry: DlqRecord; claimToken: string; expiresAt: number }
export interface ListDlqParams { cursor?: string; limit?: number; includeResolved?: boolean }
export interface DlqClaimRequest { requestId: string; leaseSeconds?: number }
export interface DlqAcknowledgeRequest { claimToken: string; receipt: string }
export interface DlqDiscardRequest { claimToken: string; reason: string }
export interface DlqResolveRequest { attemptId: string; resolution: "acknowledged" | "discarded"; evidence: string }

export function parseDlqRecord(data: Record<string, unknown>): DlqRecord {
  return {
    ...parseDlqEntry(data), id: data.id as string, status: data.status as DlqStatus,
    failedProvider: data.failed_provider as string | null,
    claimOwner: data.claim_owner as string | null, attemptId: data.attempt_id as string | null,
    claimExpiresAt: data.claim_expires_at as number | null,
    replayStartedAt: data.replay_started_at as number | null, completedAt: data.completed_at as number | null,
    resolvedBy: data.resolved_by as string | null, resolution: data.resolution as string | null,
    payloadUnavailable: data.payload_unavailable as boolean, receiptUnavailable: data.receipt_unavailable as boolean,
    action: data.action as DlqRecord["action"], replayOutcome: data.replay_outcome as DlqRecord["replayOutcome"],
  };
}
export function parseDlqPage(data: Record<string, unknown>): DlqPageResponse {
  return { entries: (data.entries as Record<string, unknown>[]).map(parseDlqRecord), nextCursor: data.next_cursor as string | null, examined: data.examined as number };
}
export function parseDlqClaim(data: Record<string, unknown>): DlqClaimResponse {
  return { entry: parseDlqRecord(data.entry as Record<string, unknown>), claimToken: data.claim_token as string, expiresAt: data.expires_at as number };
}
export function dlqEntryPath(id: string): string {
  if (!id || id === "." || id === "..") throw new Error("Invalid dead-letter ID");
  return `/v1/dlq/entries/${encodeURIComponent(id)}`;
}
