package com.acteon.client.models;

import com.fasterxml.jackson.annotation.JsonProperty;
import com.fasterxml.jackson.databind.JsonNode;
import java.util.List;

/** Retained dead letters. A recorded replay result does not imply provider success. */
public final class DlqRecovery {
    private DlqRecovery() {}
    public record Entry(String id, @JsonProperty("action_id") String actionId,
        String namespace, String tenant, String provider, @JsonProperty("action_type") String actionType,
        String error, int attempts, long timestamp, String status,
        @JsonProperty("failed_provider") String failedProvider, @JsonProperty("claim_owner") String claimOwner,
        @JsonProperty("attempt_id") String attemptId, @JsonProperty("claim_expires_at") Long claimExpiresAt,
        @JsonProperty("replay_started_at") Long replayStartedAt, @JsonProperty("completed_at") Long completedAt,
        @JsonProperty("resolved_by") String resolvedBy, String resolution,
        @JsonProperty("payload_unavailable") boolean payloadUnavailable,
        @JsonProperty("receipt_unavailable") boolean receiptUnavailable,
        JsonNode action, @JsonProperty("replay_outcome") JsonNode replayOutcome) {}
    public record Page(List<Entry> entries, @JsonProperty("next_cursor") String nextCursor, int examined) {}
    public record Claim(Entry entry, @JsonProperty("claim_token") String claimToken, @JsonProperty("expires_at") long expiresAt) {}
    public record ClaimRequest(@JsonProperty("request_id") String requestId, @JsonProperty("lease_seconds") int leaseSeconds) {}
    public record AcknowledgeRequest(@JsonProperty("claim_token") String claimToken, String receipt) {}
    public record DiscardRequest(@JsonProperty("claim_token") String claimToken, String reason) {}
    public record ResolveRequest(@JsonProperty("attempt_id") String attemptId, String resolution, String evidence) {}
}
