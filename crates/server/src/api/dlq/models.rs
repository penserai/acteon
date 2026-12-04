use acteon_core::Action;
use acteon_executor::dlq::recovery::{DeadLetterClaim, DeadLetterRecord, DeadLetterStatus};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use utoipa::{IntoParams, ToSchema};

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DlqStatsResponse {
    pub enabled: bool,
    pub count: usize,
    pub recoverable: bool,
    /// False means the count is a lower bound from one bounded page.
    pub count_is_exact: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DlqEntry {
    pub action_id: String,
    pub namespace: String,
    pub tenant: String,
    pub provider: String,
    pub action_type: String,
    pub error: String,
    pub attempts: u32,
    pub timestamp: u64,
}

/// Legacy shape retained for schema/client compatibility; drain returns 410.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DlqDrainResponse {
    pub entries: Vec<DlqEntry>,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DlqStatus {
    Available,
    Claimed,
    Replaying,
    Replayed,
    Acknowledged,
    Discarded,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DlqRecord {
    /// Stable failure identity, separate from `action_id`.
    pub id: String,
    #[serde(flatten)]
    pub entry: DlqEntry,
    pub status: DlqStatus,
    pub failed_provider: Option<String>,
    pub claim_owner: Option<String>,
    /// Public attempt correlation; cannot be used as a claim token.
    pub attempt_id: Option<String>,
    pub claim_expires_at: Option<u64>,
    pub replay_started_at: Option<u64>,
    pub completed_at: Option<u64>,
    pub resolved_by: Option<String>,
    pub resolution: Option<String>,
    pub payload_unavailable: bool,
    pub receipt_unavailable: bool,
    /// Present only in authorized detail/mutation responses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// Recorded normal dispatch HTTP status/body; presence does not imply success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay_outcome: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct ListDlqParams {
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub include_resolved: bool,
}
fn default_limit() -> usize {
    50
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DlqPageResponse {
    pub entries: Vec<DlqRecord>,
    /// Follow this cursor even when entries is empty.
    pub next_cursor: Option<String>,
    pub examined: usize,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DlqClaimRequest {
    /// A caller-generated UUID reused when retrying a lost claim response.
    pub request_id: String,
    #[serde(default = "default_lease")]
    pub lease_seconds: u32,
}
fn default_lease() -> u32 {
    60
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DlqClaimResponse {
    pub entry: DlqRecord,
    pub claim_token: String,
    pub expires_at: u64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DlqTokenRequest {
    pub claim_token: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DlqAcknowledgeRequest {
    pub claim_token: String,
    pub receipt: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DlqDiscardRequest {
    pub claim_token: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DlqResolution {
    Acknowledged,
    Discarded,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DlqResolveRequest {
    pub attempt_id: String,
    pub resolution: DlqResolution,
    /// Operator evidence from reconciling the provider/dispatch result.
    pub evidence: String,
}

pub(super) fn timestamp(value: SystemTime) -> u64 {
    value
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}
pub(super) fn attempt_id(claim: &DeadLetterClaim) -> String {
    format!("{:x}", Sha256::digest(claim.token.as_bytes()))
}
pub(super) fn claim(record: &DeadLetterRecord) -> Option<&DeadLetterClaim> {
    match &record.status {
        DeadLetterStatus::Available => None,
        DeadLetterStatus::Claimed { claim, .. }
        | DeadLetterStatus::Replaying { claim, .. }
        | DeadLetterStatus::Replayed { claim, .. }
        | DeadLetterStatus::Acknowledged { claim, .. }
        | DeadLetterStatus::Discarded { claim, .. } => Some(claim),
    }
}

impl DlqRecord {
    pub(super) fn from_record(record: DeadLetterRecord, details: bool) -> Self {
        let claim_owner = claim(&record).map(|claim| claim.owner.clone());
        let attempt_id = claim(&record).map(attempt_id);
        let mut result = Self {
            id: record.entry.id.clone(),
            entry: DlqEntry {
                action_id: record.entry.action.id.to_string(),
                namespace: record.entry.action.namespace.to_string(),
                tenant: record.entry.action.tenant.to_string(),
                provider: record.entry.action.provider.to_string(),
                action_type: record.entry.action.action_type.clone(),
                error: record.entry.error.clone(),
                attempts: record.entry.attempts,
                timestamp: timestamp(record.entry.timestamp),
            },
            failed_provider: record.entry.failed_provider.clone(),
            status: DlqStatus::Available,
            claim_owner,
            attempt_id,
            claim_expires_at: None,
            replay_started_at: None,
            completed_at: None,
            resolved_by: None,
            resolution: None,
            payload_unavailable: record.payload_unavailable,
            receipt_unavailable: record.receipt_unavailable,
            action: (details && !record.payload_unavailable).then_some(record.entry.action),
            replay_outcome: if details { record.replay_outcome } else { None },
        };
        match record.status {
            DeadLetterStatus::Available => {}
            DeadLetterStatus::Claimed { expires_at, .. } => {
                result.status = DlqStatus::Claimed;
                result.claim_expires_at = Some(timestamp(expires_at));
            }
            DeadLetterStatus::Replaying { started_at, .. } => {
                result.status = DlqStatus::Replaying;
                result.replay_started_at = Some(timestamp(started_at));
            }
            DeadLetterStatus::Replayed { completed_at, .. } => {
                result.status = DlqStatus::Replayed;
                result.completed_at = Some(timestamp(completed_at));
            }
            DeadLetterStatus::Acknowledged {
                receipt,
                completed_at,
                resolved_by,
                ..
            } => {
                result.status = DlqStatus::Acknowledged;
                result.completed_at = Some(timestamp(completed_at));
                result.resolution = Some(receipt);
                result.resolved_by = Some(resolved_by);
            }
            DeadLetterStatus::Discarded {
                reason,
                completed_at,
                resolved_by,
                ..
            } => {
                result.status = DlqStatus::Discarded;
                result.completed_at = Some(timestamp(completed_at));
                result.resolution = Some(reason);
                result.resolved_by = Some(resolved_by);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utoipa::OpenApi;

    #[test]
    fn recovery_wire_fixture_and_openapi_include_all_new_contracts() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../clients/contract-fixtures/dlq-recovery.json"
        ))
        .unwrap();
        let record: DlqRecord = serde_json::from_value(fixture["record"].clone()).unwrap();
        assert_eq!(record.entry.action_id, "action-1");
        assert_eq!(record.action.as_ref().unwrap().payload["value"], "original");
        assert_eq!(
            record.replay_outcome.as_ref().unwrap(),
            &fixture["record"]["replay_outcome"]
        );
        let request: DlqResolveRequest =
            serde_json::from_value(fixture["resolve_request"].clone()).unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            fixture["resolve_request"]
        );
        let page: DlqPageResponse = serde_json::from_value(fixture["empty_page"].clone()).unwrap();
        assert!(page.entries.is_empty());
        assert!(page.next_cursor.is_some());
        let api = serde_json::to_value(crate::api::openapi::ApiDoc::openapi()).unwrap();
        for name in [
            "DlqRecord",
            "DlqStatus",
            "DlqPageResponse",
            "DlqClaimRequest",
            "DlqClaimResponse",
            "DlqTokenRequest",
            "DlqAcknowledgeRequest",
            "DlqDiscardRequest",
            "DlqResolveRequest",
            "DlqResolution",
        ] {
            assert!(
                api["components"]["schemas"].get(name).is_some(),
                "missing schema {name}"
            );
        }
        for suffix in [
            "",
            "/claim",
            "/replay",
            "/acknowledge",
            "/discard",
            "/resolve",
        ] {
            assert!(
                api["paths"]
                    .get(format!("/v1/dlq/entries/{{id}}{suffix}"))
                    .is_some()
            );
        }
    }
}
