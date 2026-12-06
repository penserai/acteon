use super::*;

async fn peer_response(
    response: reqwest::Response,
    source: &AgentServiceReceipt,
) -> Result<AgentPeerSendReceipt, Error> {
    if !response.status().is_success() {
        return Err(Error::Http {
            status: response.status().as_u16(),
            message: response
                .text()
                .await
                .map_err(|error| Error::Connection(error.to_string()))?,
        });
    }
    if response
        .headers()
        .get("a2a-version")
        .and_then(|value| value.to_str().ok())
        != Some(A2A_PROTOCOL_VERSION)
    {
        return Err(Error::Deserialization(
            "agent peer response version missing or unsupported".into(),
        ));
    }
    let receipt: AgentPeerSendReceipt = response
        .json()
        .await
        .map_err(|error| Error::Deserialization(error.to_string()))?;
    let valid_submission = valid_attempt_id(&receipt.submission_id);
    let valid_status = match &receipt.status {
        AgentPeerSendStatus::Uncertain => true,
        AgentPeerSendStatus::Accepted { task } => {
            task_matches(task, &source.namespace, &source.tenant, None)
        }
        AgentPeerSendStatus::Rejected { code } => {
            !code.is_empty()
                && code.len() <= 1024
                && code.trim() == code
                && !code.chars().any(char::is_control)
        }
    };
    if !valid_submission || !valid_status {
        return Err(Error::Deserialization(
            "agent peer receipt missing or malformed".into(),
        ));
    }
    Ok(receipt)
}

async fn peer_cancel_response(
    response: reqwest::Response,
    source: &AgentServiceReceipt,
    peer: &AgentPeerSendReceipt,
) -> Result<AgentPeerCancelReceipt, Error> {
    if !response.status().is_success() {
        return Err(Error::Http {
            status: response.status().as_u16(),
            message: response
                .text()
                .await
                .map_err(|error| Error::Connection(error.to_string()))?,
        });
    }
    if response
        .headers()
        .get("a2a-version")
        .and_then(|value| value.to_str().ok())
        != Some(A2A_PROTOCOL_VERSION)
    {
        return Err(Error::Deserialization(
            "agent peer cancellation response version missing or unsupported".into(),
        ));
    }
    let receipt: AgentPeerCancelReceipt = response
        .json()
        .await
        .map_err(|error| Error::Deserialization(error.to_string()))?;
    let accepted_task_id = match &peer.status {
        AgentPeerSendStatus::Accepted { task } => task.id.as_str(),
        _ => {
            return Err(Error::Configuration(
                "agent peer cancellation requires an accepted peer receipt".into(),
            ));
        }
    };
    let valid_status = match &receipt.status {
        AgentPeerCancelStatus::Unsupported | AgentPeerCancelStatus::Uncertain => true,
        AgentPeerCancelStatus::Rejected { code } => {
            !code.is_empty()
                && code.len() <= 1024
                && code.trim() == code
                && !code.chars().any(char::is_control)
        }
        AgentPeerCancelStatus::Restricted { task } => {
            task_matches(
                task,
                &source.namespace,
                &source.tenant,
                Some(accepted_task_id),
            ) && !task.status.state.is_terminal()
        }
        AgentPeerCancelStatus::Reconciled { task } => {
            task_matches(
                task,
                &source.namespace,
                &source.tenant,
                Some(accepted_task_id),
            ) && task.status.state.is_terminal()
        }
    };
    if receipt.submission_id != peer.submission_id
        || !valid_attempt_id(&receipt.cancellation_id)
        || !valid_status
    {
        return Err(Error::Deserialization(
            "agent peer cancellation receipt missing or malformed".into(),
        ));
    }
    Ok(receipt)
}

async fn peer_continuation_response(
    response: reqwest::Response,
    source: &AgentServiceReceipt,
    peer: &AgentPeerSendReceipt,
) -> Result<AgentPeerContinuationReceipt, Error> {
    if !response.status().is_success() {
        return Err(Error::Http {
            status: response.status().as_u16(),
            message: response
                .text()
                .await
                .map_err(|error| Error::Connection(error.to_string()))?,
        });
    }
    if response
        .headers()
        .get("a2a-version")
        .and_then(|value| value.to_str().ok())
        != Some(A2A_PROTOCOL_VERSION)
    {
        return Err(Error::Deserialization(
            "agent peer continuation response version missing or unsupported".into(),
        ));
    }
    let receipt: AgentPeerContinuationReceipt = response
        .json()
        .await
        .map_err(|error| Error::Deserialization(error.to_string()))?;
    let accepted_task_id = match &peer.status {
        AgentPeerSendStatus::Accepted { task } => task.id.as_str(),
        _ => {
            return Err(Error::Configuration(
                "agent peer continuation requires an accepted peer receipt".into(),
            ));
        }
    };
    let valid_status = match &receipt.status {
        AgentPeerContinuationStatus::Uncertain => true,
        AgentPeerContinuationStatus::Accepted {
            task,
            progress_cursor,
        } => {
            task_matches(
                task,
                &source.namespace,
                &source.tenant,
                Some(accepted_task_id),
            ) && valid_progress_cursor(progress_cursor)
        }
        AgentPeerContinuationStatus::Rejected { code } => {
            !code.is_empty()
                && code.len() <= 1024
                && code.trim() == code
                && !code.chars().any(char::is_control)
        }
    };
    if receipt.submission_id != peer.submission_id
        || !valid_attempt_id(&receipt.continuation_id)
        || !valid_status
    {
        return Err(Error::Deserialization(
            "agent peer continuation receipt missing or malformed".into(),
        ));
    }
    Ok(receipt)
}

async fn peer_authorization_response(
    response: reqwest::Response,
    source: &AgentServiceReceipt,
    peer: &AgentPeerSendReceipt,
    challenge_id: &str,
) -> Result<AgentPeerAuthorizationReceipt, Error> {
    if !response.status().is_success() {
        return Err(Error::Http {
            status: response.status().as_u16(),
            message: response
                .text()
                .await
                .map_err(|error| Error::Connection(error.to_string()))?,
        });
    }
    if response
        .headers()
        .get("a2a-version")
        .and_then(|value| value.to_str().ok())
        != Some(A2A_PROTOCOL_VERSION)
    {
        return Err(Error::Deserialization(
            "agent peer authorization response version missing or unsupported".into(),
        ));
    }
    let receipt: AgentPeerAuthorizationReceipt = response
        .json()
        .await
        .map_err(|error| Error::Deserialization(error.to_string()))?;
    let accepted_task_id = match &peer.status {
        AgentPeerSendStatus::Accepted { task } => task.id.as_str(),
        _ => {
            return Err(Error::Configuration(
                "agent peer authorization requires an accepted peer receipt".into(),
            ));
        }
    };
    let valid_status = match &receipt.status {
        AgentPeerAuthorizationStatus::Uncertain => true,
        AgentPeerAuthorizationStatus::Resolved {
            task,
            progress_cursor,
        } => {
            task_matches(
                task,
                &source.namespace,
                &source.tenant,
                Some(accepted_task_id),
            ) && valid_progress_cursor(progress_cursor)
                && matches!(
                    task.status.state,
                    TaskState::Working
                        | TaskState::Completed
                        | TaskState::InputRequired
                        | TaskState::AuthRequired
                )
                && (task.status.state != TaskState::AuthRequired
                    || task.pending_approval_id.as_deref() != Some(challenge_id))
        }
        AgentPeerAuthorizationStatus::Rejected { code } => {
            !code.is_empty()
                && code.len() <= 1024
                && code.trim() == code
                && !code.chars().any(char::is_control)
        }
    };
    if receipt.submission_id != peer.submission_id
        || !valid_attempt_id(&receipt.authorization_id)
        || !valid_status
    {
        return Err(Error::Deserialization(
            "agent peer authorization receipt missing or malformed".into(),
        ));
    }
    Ok(receipt)
}

impl ActeonClient {
    /// List current safe selection options for an accepted source task. The
    /// returned registry description is untrusted and a later send rechecks all
    /// authority.
    pub async fn agent_service_discover_peers(
        &self,
        source: &AgentServiceReceipt,
        skill: &str,
    ) -> Result<Vec<AgentPeerSelectionOption>, Error> {
        if !valid_peer_token(skill) || skill == "*" {
            return Err(Error::Configuration("invalid exact peer skill".into()));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/peers",
            segment(&source.agent)?,
            segment(&source.task_id)?,
        );
        let response = self
            .add_auth(self.client.get(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .query(&[("skill", skill)])
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        if !response.status().is_success() {
            return Err(Error::Http {
                status: response.status().as_u16(),
                message: response
                    .text()
                    .await
                    .map_err(|error| Error::Connection(error.to_string()))?,
            });
        }
        if response
            .headers()
            .get("a2a-version")
            .and_then(|value| value.to_str().ok())
            != Some(A2A_PROTOCOL_VERSION)
        {
            return Err(Error::Deserialization(
                "agent peer discovery response version missing or unsupported".into(),
            ));
        }
        let discovered: AgentPeerDiscoveryResponse = response
            .json()
            .await
            .map_err(|error| Error::Deserialization(error.to_string()))?;
        let unique = discovered
            .peers
            .iter()
            .map(|option| option.agent_id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if discovered.peers.len() > 128
            || unique.len() != discovered.peers.len()
            || !discovered
                .peers
                .iter()
                .all(|option| valid_peer_option(option, skill))
        {
            return Err(Error::Deserialization(
                "agent peer discovery response missing or malformed".into(),
            ));
        }
        Ok(discovered.peers)
    }

    /// Submit from an accepted source-agent task to one configured peer. The
    /// source task is an opaque host lookup; no authority fields are sent.
    pub async fn agent_service_send_peer(
        &self,
        source: &AgentServiceReceipt,
        target: &str,
        skill: &str,
        message: &TaskMessage,
    ) -> Result<AgentPeerSendReceipt, Error> {
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/peers/{}/{}/message:send",
            segment(&source.agent)?,
            segment(&source.task_id)?,
            segment(target)?,
            segment(skill)?,
        );
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .json(&serde_json::json!({"message":message}))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        peer_response(response, source).await
    }

    /// Revalidate current authority, fetch the accepted remote task once and
    /// return the journaled snapshot. This call never resubmits the message.
    pub async fn agent_service_refresh_peer(
        &self,
        source: &AgentServiceReceipt,
        target: &str,
        skill: &str,
        peer: &AgentPeerSendReceipt,
    ) -> Result<AgentPeerSendReceipt, Error> {
        if !valid_attempt_id(&peer.submission_id) {
            return Err(Error::Configuration(
                "invalid agent peer submission identity".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/peers/{}/{}/submissions/{}:refresh",
            segment(&source.agent)?,
            segment(&source.task_id)?,
            segment(target)?,
            segment(skill)?,
            segment(&peer.submission_id)?,
        );
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        let refreshed = peer_response(response, source).await?;
        if refreshed.submission_id != peer.submission_id {
            return Err(Error::Deserialization(
                "agent peer submission identity mismatch".into(),
            ));
        }
        let same_disposition = match (&peer.status, &refreshed.status) {
            (AgentPeerSendStatus::Uncertain, AgentPeerSendStatus::Uncertain) => true,
            (
                AgentPeerSendStatus::Accepted { task: prior },
                AgentPeerSendStatus::Accepted { task: current },
            ) => prior.id == current.id,
            (
                AgentPeerSendStatus::Rejected { code: prior },
                AgentPeerSendStatus::Rejected { code: current },
            ) => prior == current,
            _ => false,
        };
        if !same_disposition {
            return Err(Error::Deserialization(
                "agent peer refresh changed durable disposition".into(),
            ));
        }
        Ok(refreshed)
    }

    /// Request at most one remote cancellation. An uncertain result is durable
    /// and this helper never retries it; use peer refresh to observe finality.
    pub async fn agent_service_cancel_peer(
        &self,
        source: &AgentServiceReceipt,
        target: &str,
        skill: &str,
        peer: &AgentPeerSendReceipt,
    ) -> Result<AgentPeerCancelReceipt, Error> {
        if !valid_attempt_id(&peer.submission_id)
            || !matches!(
                &peer.status,
                AgentPeerSendStatus::Accepted { task }
                    if task_matches(task, &source.namespace, &source.tenant, None)
            )
        {
            return Err(Error::Configuration(
                "agent peer cancellation requires an accepted peer receipt".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/peers/{}/{}/submissions/{}:cancel",
            segment(&source.agent)?,
            segment(&source.task_id)?,
            segment(target)?,
            segment(skill)?,
            segment(&peer.submission_id)?,
        );
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        peer_cancel_response(response, source, peer).await
    }

    /// Respond once to the accepted peer task's active input challenge. The
    /// response must remain unbound; the server injects the retained task,
    /// context, and challenge identifiers before durable delivery.
    pub async fn agent_service_continue_peer(
        &self,
        source: &AgentServiceReceipt,
        target: &str,
        skill: &str,
        peer: &AgentPeerSendReceipt,
        response: &TaskMessage,
    ) -> Result<AgentPeerContinuationReceipt, Error> {
        if !valid_attempt_id(&peer.submission_id)
            || !matches!(
                &peer.status,
                AgentPeerSendStatus::Accepted { task }
                    if task_matches(task, &source.namespace, &source.tenant, None)
            )
            || response.role != acteon_core::TaskRole::User
            || response.task_id.is_some()
            || response.context_id.is_some()
            || response
                .metadata
                .contains_key(acteon_core::TASK_CHALLENGE_ID_METADATA_KEY)
        {
            return Err(Error::Configuration(
                "agent peer continuation requires an accepted peer and unbound user response"
                    .into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/peers/{}/{}/submissions/{}/message:send",
            segment(&source.agent)?,
            segment(&source.task_id)?,
            segment(target)?,
            segment(skill)?,
            segment(&peer.submission_id)?,
        );
        let wire = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .json(&serde_json::json!({"message":response}))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        peer_continuation_response(wire, source, peer).await
    }

    /// Ask the remote host to resolve one exact authorization challenge. The
    /// challenge is an opaque selector; credentials remain at the target.
    pub async fn agent_service_authorize_peer(
        &self,
        source: &AgentServiceReceipt,
        target: &str,
        skill: &str,
        peer: &AgentPeerSendReceipt,
        challenge_id: &str,
    ) -> Result<AgentPeerAuthorizationReceipt, Error> {
        if !valid_attempt_id(&peer.submission_id)
            || !valid_challenge_id(challenge_id)
            || !matches!(
                &peer.status,
                AgentPeerSendStatus::Accepted { task }
                    if task_matches(task, &source.namespace, &source.tenant, None)
            )
        {
            return Err(Error::Configuration(
                "agent peer authorization requires an accepted peer and valid challenge".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/peers/{}/{}/submissions/{}/authorization:resolve",
            segment(&source.agent)?,
            segment(&source.task_id)?,
            segment(target)?,
            segment(skill)?,
            segment(&peer.submission_id)?,
        );
        let wire = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .json(&serde_json::json!({"challengeId":challenge_id}))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        peer_authorization_response(wire, source, peer, challenge_id).await
    }
}
