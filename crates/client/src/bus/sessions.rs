use super::*;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenSessionRequest {
    pub request_id: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReceiveRequest {
    pub max_messages: usize,
    pub wait_ms: u64,
}
impl Default for ReceiveRequest {
    fn default() -> Self {
        Self {
            max_messages: 64,
            wait_ms: 10_000,
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptRequest {
    pub receipt_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResponse {
    pub session_id: String,
    pub consumer_group: String,
    pub phase: String,
    pub assignment_epoch: u64,
    pub partitions: Vec<i32>,
    pub pending: usize,
    pub buffered_bytes: usize,
    pub closed_reason: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDelivery {
    pub receipt_id: String,
    pub message: serde_json::Value,
    pub partition: i32,
    /// Last consumed offset; acknowledgement accepts only the opaque receipt ID.
    pub offset: i64,
    pub assignment_epoch: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiveResponse {
    pub deliveries: Vec<SessionDelivery>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptPosition {
    pub partition: i32,
    pub offset: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptResponse {
    pub consumer_group: String,
    pub positions: Vec<ReceiptPosition>,
    pub remaining_in_flight: usize,
}

impl ActeonClient {
    /// Open a live, owner-bound consumer. Retry with the same request ID on the same server.
    pub async fn open_bus_session(
        &self,
        id: &str,
        request_id: &str,
    ) -> Result<SessionResponse, Error> {
        let url = self.subscription_url(id, Some("sessions"));
        self.bus_session_json(self.client.post(url).json(&OpenSessionRequest {
            request_id: request_id.into(),
        }))
        .await
    }
    pub async fn get_bus_session(&self, id: &str, session: &str) -> Result<SessionResponse, Error> {
        self.bus_session_json(self.client.get(self.bus_session_url(id, session, None)))
            .await
    }
    /// Receive or replay the pending batch. A lost response retains the same receipt IDs.
    pub async fn receive_bus_session(
        &self,
        id: &str,
        session: &str,
        request: &ReceiveRequest,
    ) -> Result<ReceiveResponse, Error> {
        self.bus_session_json(
            self.client
                .post(self.bus_session_url(id, session, Some("receive")))
                .json(request),
        )
        .await
    }
    /// Validate the complete prefix and derive checkpoint positions without committing.
    pub async fn validate_bus_receipts(
        &self,
        id: &str,
        session: &str,
        receipt_ids: &[String],
    ) -> Result<ReceiptResponse, Error> {
        self.bus_session_json(
            self.client
                .post(self.bus_session_url(id, session, Some("validate")))
                .json(&ReceiptRequest {
                    receipt_ids: receipt_ids.to_vec(),
                }),
        )
        .await
    }
    /// Persist processing state and outputs BEFORE acknowledging. Retries are bounded
    /// by session lifetime, assignment ownership, and acknowledgement history retention.
    pub async fn acknowledge_bus_receipts(
        &self,
        id: &str,
        session: &str,
        receipt_ids: &[String],
    ) -> Result<ReceiptResponse, Error> {
        self.bus_session_json(
            self.client
                .post(self.bus_session_url(id, session, Some("ack")))
                .json(&ReceiptRequest {
                    receipt_ids: receipt_ids.to_vec(),
                }),
        )
        .await
    }
    pub async fn close_bus_session(&self, id: &str, session: &str) -> Result<(), Error> {
        let response = self
            .add_auth(self.client.delete(self.bus_session_url(id, session, None)))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(map_error(response).await)
        }
    }
    fn bus_session_url(&self, id: &str, session: &str, suffix: Option<&str>) -> String {
        let base = self.subscription_url(id, Some("sessions"));
        let session = encode_segment(session);
        match suffix {
            Some(s) => format!("{base}/{session}/{s}"),
            None => format!("{base}/{session}"),
        }
    }
    async fn bus_session_json<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, Error> {
        let response = self
            .add_auth(request)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if response.status().is_success() {
            response
                .json()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(response).await)
        }
    }
}

/// A bounded metadata page. Full original messages are fetched separately.
#[cfg(feature = "stream-processing")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageQuarantinePage {
    pub entries: Vec<StageQuarantineSummary>,
    pub next_after: Option<String>,
    pub checkpoint_generation: u64,
}
#[cfg(feature = "stream-processing")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageQuarantineSummary {
    pub id: String,
    pub position: acteon_bus::StreamPosition,
    pub failed_at: DateTime<Utc>,
    pub failure: acteon_bus::StreamInputFailure,
    pub contract_sha256: Option<String>,
    pub reason: String,
}
#[cfg(feature = "stream-processing")]
impl ActeonClient {
    fn stage_url(&self, id: &str) -> String {
        format!("{}/v1/bus/stages/{}", self.base_url, encode_segment(id))
    }
    pub async fn stream_stage_status(
        &self,
        id: &str,
    ) -> Result<acteon_bus::StreamStageMetrics, Error> {
        self.bus_session_json(self.client.get(self.stage_url(id)))
            .await
    }
    pub async fn list_stage_quarantine(
        &self,
        id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StageQuarantinePage, Error> {
        let mut request = self
            .client
            .get(format!("{}/quarantine", self.stage_url(id)))
            .query(&[("limit", limit.to_string())]);
        if let Some(after) = after {
            request = request.query(&[("after", after)]);
        }
        self.bus_session_json(request).await
    }
    pub async fn get_stage_quarantined_input(
        &self,
        id: &str,
        entry: &str,
    ) -> Result<acteon_bus::StreamQuarantinedInput, Error> {
        self.bus_session_json(self.client.get(format!(
            "{}/quarantine/{}",
            self.stage_url(id),
            encode_segment(entry)
        )))
        .await
    }
    /// Explicit removal only: never rewinds sources or runs a processor.
    pub async fn discard_stage_quarantined_input(
        &self,
        id: &str,
        entry: &str,
    ) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Discard {
            discarded: bool,
        }
        let result: Discard = self
            .bus_session_json(self.client.delete(format!(
                "{}/quarantine/{}",
                self.stage_url(id),
                encode_segment(entry)
            )))
            .await?;
        Ok(result.discarded)
    }
}

#[cfg(all(test, feature = "stream-processing"))]
mod stage_operator_tests {
    use super::*;
    #[test]
    fn stage_paths_encode_each_scope_segment() {
        let client = ActeonClient::new("http://localhost:8080/");
        assert_eq!(
            client.stage_url("stage#x%y"),
            "http://localhost:8080/v1/bus/stages/stage%23x%25y"
        );
    }
}

#[cfg(feature = "stream-processing")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestStageReplay {
    pub request_id: uuid::Uuid,
    pub reason: String,
    pub payload: serde_json::Value,
}
#[cfg(feature = "stream-processing")]
impl ActeonClient {
    pub async fn request_stage_replay(
        &self,
        id: &str,
        entry: &str,
        request: &RequestStageReplay,
    ) -> Result<acteon_bus::StreamReplayAudit, Error> {
        self.bus_session_json(
            self.client
                .post(format!(
                    "{}/quarantine/{}/replay",
                    self.stage_url(id),
                    encode_segment(entry)
                ))
                .json(request),
        )
        .await
    }
    pub async fn get_stage_replay_audit(
        &self,
        id: &str,
        request: uuid::Uuid,
    ) -> Result<acteon_bus::StreamReplayAudit, Error> {
        self.bus_session_json(
            self.client
                .get(format!("{}/replays/{request}", self.stage_url(id))),
        )
        .await
    }
}

#[cfg(feature = "stream-processing")]
impl ActeonClient {
    pub async fn control_stage(
        &self,
        id: &str,
        request: &acteon_bus::StreamStageControlRequest,
    ) -> Result<acteon_bus::StreamStageControlAudit, Error> {
        self.bus_session_json(
            self.client
                .post(format!("{}/control", self.stage_url(id)))
                .json(request),
        )
        .await
    }
    pub async fn get_stage_control_audit(
        &self,
        id: &str,
        request: uuid::Uuid,
    ) -> Result<acteon_bus::StreamStageControlAudit, Error> {
        self.bus_session_json(
            self.client
                .get(format!("{}/controls/{request}", self.stage_url(id))),
        )
        .await
    }
}
