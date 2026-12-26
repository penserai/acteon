//! Explicit, scoped recovery. No operation automatically retries provider execution.
use crate::{ActeonClient, DlqEntry, Error, PermitReference};
use acteon_core::Action;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlqStatus {
    Available,
    Claimed,
    Replaying,
    Replayed,
    Acknowledged,
    Discarded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DlqPageResponse {
    pub entries: Vec<DlqRecord>,
    /// Follow this cursor even when entries is empty.
    pub next_cursor: Option<String>,
    pub examined: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Clone, Serialize, Deserialize)]
pub struct DlqClaimResponse {
    pub entry: DlqRecord,
    pub claim_token: String,
    pub expires_at: u64,
}

impl std::fmt::Debug for DlqClaimResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DlqClaimResponse")
            .field("entry", &self.entry)
            .field("claim_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DlqTokenRequest {
    pub claim_token: String,
}

impl std::fmt::Debug for DlqTokenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DlqTokenRequest")
            .field("claim_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DlqAcknowledgeRequest {
    pub claim_token: String,
    pub receipt: String,
}

impl std::fmt::Debug for DlqAcknowledgeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DlqAcknowledgeRequest")
            .field("claim_token", &"[REDACTED]")
            .field("receipt", &self.receipt)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DlqDiscardRequest {
    pub claim_token: String,
    pub reason: String,
}

impl std::fmt::Debug for DlqDiscardRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DlqDiscardRequest")
            .field("claim_token", &"[REDACTED]")
            .field("reason", &self.reason)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlqResolution {
    Acknowledged,
    Discarded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DlqResolveRequest {
    pub attempt_id: String,
    pub resolution: DlqResolution,
    /// Operator evidence from reconciling the provider/dispatch result.
    pub evidence: String,
}

impl ActeonClient {
    /// Inspect one bounded page. Follow the cursor even when entries is empty.
    pub async fn dlq_entries(&self, params: &ListDlqParams) -> Result<DlqPageResponse, Error> {
        let request = self
            .client
            .get(format!("{}/v1/dlq/entries", self.base_url))
            .query(params);
        self.dlq_response(request).await
    }

    /// Inspect retained input and replay receipts. Requires operations permission.
    pub async fn dlq_entry(&self, id: &str) -> Result<DlqRecord, Error> {
        self.dlq_response(self.client.get(self.dlq_entry_url(id)?))
            .await
    }

    /// Reuse the same request ID when recovering a lost claim response.
    pub async fn dlq_claim(
        &self,
        id: &str,
        request: &DlqClaimRequest,
    ) -> Result<DlqClaimResponse, Error> {
        self.dlq_response(
            self.client
                .post(format!("{}/claim", self.dlq_entry_url(id)?))
                .json(request),
        )
        .await
    }

    /// Replay through current dispatch admission. A recorded result is not necessarily
    /// provider success. An uncertain replay must be inspected and reconciled.
    pub async fn dlq_replay(
        &self,
        id: &str,
        claim_token: &str,
        permits: Option<&[PermitReference]>,
    ) -> Result<DlqRecord, Error> {
        let mut request = self
            .client
            .post(format!("{}/replay", self.dlq_entry_url(id)?))
            .json(&DlqTokenRequest {
                claim_token: claim_token.into(),
            });
        if let Some(permits) = permits {
            request = request.header(
                "x-acteon-execution-permits",
                serde_json::to_string(permits).map_err(|e| Error::Configuration(e.to_string()))?,
            );
        }
        self.dlq_response(request).await
    }

    /// Record resolution evidence without deleting the retained input.
    pub async fn dlq_acknowledge(
        &self,
        id: &str,
        request: &DlqAcknowledgeRequest,
    ) -> Result<DlqRecord, Error> {
        self.dlq_response(
            self.client
                .post(format!("{}/acknowledge", self.dlq_entry_url(id)?))
                .json(request),
        )
        .await
    }

    /// Explicitly discard a claimed entry with a reason.
    pub async fn dlq_discard(
        &self,
        id: &str,
        request: &DlqDiscardRequest,
    ) -> Result<DlqRecord, Error> {
        self.dlq_response(
            self.client
                .post(format!("{}/discard", self.dlq_entry_url(id)?))
                .json(request),
        )
        .await
    }

    /// Resolve an uncertain or recorded attempt using independently checked evidence.
    /// This operation never dispatches an action.
    pub async fn dlq_resolve(
        &self,
        id: &str,
        request: &DlqResolveRequest,
    ) -> Result<DlqRecord, Error> {
        self.dlq_response(
            self.client
                .post(format!("{}/resolve", self.dlq_entry_url(id)?))
                .json(request),
        )
        .await
    }

    fn dlq_entry_url(&self, id: &str) -> Result<String, Error> {
        if matches!(id, "" | "." | "..") {
            return Err(Error::Configuration("invalid dead-letter ID".into()));
        }
        let id = percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC);
        Ok(format!("{}/v1/dlq/entries/{id}", self.base_url))
    }

    async fn dlq_response<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, Error> {
        let response = self
            .add_auth(request)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if !status.is_success() {
            return Err(Error::Http {
                status: status.as_u16(),
                message: body,
            });
        }
        serde_json::from_str(&body).map_err(|e| Error::Deserialization(e.to_string()))
    }
}

impl Default for ListDlqParams {
    fn default() -> Self {
        Self {
            cursor: None,
            limit: 50,
            include_resolved: false,
        }
    }
}
