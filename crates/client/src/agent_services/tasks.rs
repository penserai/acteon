use super::*;

impl ActeonClient {
    /// Open a host-profiled authorization challenge as the configured recipient
    /// agent. Only an opaque verifier request handle crosses this API.
    pub async fn agent_service_request_authorization(
        &self,
        agent: &str,
        task_id: &str,
        authorization_request_id: &str,
    ) -> Result<Task, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/authorization:request",
            segment(agent)?,
            segment(task_id)?,
        );
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .json(&serde_json::json!({
                "authorizationRequestId": authorization_request_id,
            }))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        let task = response_task(response).await?;
        if !task_matches(&task, namespace, tenant, Some(task_id)) {
            return Err(Error::Deserialization(
                "agent service task identity mismatch".into(),
            ));
        }
        Ok(task)
    }

    /// Resolve one exact authorization challenge as the original requester.
    /// Credential material remains at the verifier and is never a method input.
    pub async fn agent_service_resolve_authorization(
        &self,
        receipt: &AgentServiceReceipt,
        challenge_id: &str,
    ) -> Result<Task, Error> {
        if !valid_source(&receipt.source_context) {
            return Err(Error::Configuration(
                "invalid agent service source context".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/authorization:resolve",
            segment(&receipt.agent)?,
            segment(&receipt.task_id)?,
        );
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(AGENT_SOURCE_CONTEXT_HEADER, &receipt.source_context)
            .json(&serde_json::json!({"challengeId": challenge_id}))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        let task = response_task(response).await?;
        if !task_matches(
            &task,
            &receipt.namespace,
            &receipt.tenant,
            Some(&receipt.task_id),
        ) {
            return Err(Error::Deserialization(
                "agent service task identity mismatch".into(),
            ));
        }
        Ok(task)
    }

    /// Submit once with a stable message ID; retain the receipt separately from
    /// model data. On response loss, reuse that same message identity.
    pub async fn agent_service_send_message(
        &self,
        agent: &str,
        message: &TaskMessage,
    ) -> Result<AgentServiceReceipt, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        self.agent_service_send_message_inner(namespace, tenant, agent, message, None)
            .await
    }

    /// Submit under an existing verified parent context. This only carries
    /// references; the server recovers authority and verifies current permits.
    pub async fn agent_service_send_message_with_parent(
        &self,
        agent: &str,
        message: &TaskMessage,
        parent: AgentServiceParent<'_>,
    ) -> Result<AgentServiceReceipt, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        self.agent_service_send_message_inner(namespace, tenant, agent, message, Some(parent))
            .await
    }

    async fn agent_service_send_message_inner(
        &self,
        namespace: &str,
        tenant: &str,
        agent: &str,
        message: &TaskMessage,
        parent: Option<AgentServiceParent<'_>>,
    ) -> Result<AgentServiceReceipt, Error> {
        let path = format!("/a2a/agents/{}/v1/message:send", segment(agent)?);
        let mut request = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION);
        if let Some(parent) = parent {
            if parent.permits.is_empty() {
                return Err(Error::Configuration(
                    "delegated agent service invocation requires permits".into(),
                ));
            }
            let context = serde_json::to_vec(parent.execution_context)
                .map_err(|e| Error::Configuration(e.to_string()))?;
            let permits = serde_json::to_string(parent.permits)
                .map_err(|e| Error::Configuration(e.to_string()))?;
            request = request
                .header(
                    AGENT_EXECUTION_CONTEXT_HEADER,
                    URL_SAFE_NO_PAD.encode(context),
                )
                .header(EXECUTION_PERMITS_HEADER, permits);
        }
        let response = request
            .json(&serde_json::json!({"message":message}))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let source = response
            .headers()
            .get(AGENT_SOURCE_CONTEXT_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let task = response_task(response).await?;
        let source = source.filter(|s| valid_source(s)).ok_or_else(|| {
            Error::Deserialization(
                "agent service admission source context missing or malformed".into(),
            )
        })?;
        if !task_matches(&task, namespace, tenant, None) {
            return Err(Error::Deserialization(
                "agent service task scope mismatch".into(),
            ));
        }
        Ok(AgentServiceReceipt {
            task_id: task.id.clone(),
            task,
            namespace: namespace.into(),
            tenant: tenant.into(),
            agent: agent.into(),
            source_context: source,
        })
    }
    /// Stop future starts for the original accepted job. No automatic retry;
    /// response loss requires an explicit retry with the same retained receipt.
    pub async fn agent_service_stop_task(
        &self,
        receipt: &AgentServiceReceipt,
    ) -> Result<AgentServiceStopReceipt, Error> {
        if !valid_source(&receipt.source_context) {
            return Err(Error::Configuration(
                "invalid agent service source context".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/stop",
            segment(&receipt.agent)?,
            segment(&receipt.task_id)?
        );
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(AGENT_SOURCE_CONTEXT_HEADER, &receipt.source_context)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if !response.status().is_success() {
            return Err(Error::Http {
                status: response.status().as_u16(),
                message: response
                    .text()
                    .await
                    .map_err(|e| Error::Connection(e.to_string()))?,
            });
        }
        if response
            .headers()
            .get("a2a-version")
            .and_then(|v| v.to_str().ok())
            != Some(A2A_PROTOCOL_VERSION)
        {
            return Err(Error::Deserialization(
                "agent service response version missing or unsupported".into(),
            ));
        }
        let stopped: AgentServiceStopReceipt = response
            .json()
            .await
            .map_err(|e| Error::Deserialization(e.to_string()))?;
        if !stopped.future_starts_blocked
            || (stopped.cancellation_confirmed
                && stopped.task.status.state != acteon_core::TaskState::Canceled)
            || stopped
                .provider_abort
                .as_ref()
                .is_some_and(|status| !status.valid())
            || !task_matches(
                &stopped.task,
                &receipt.namespace,
                &receipt.tenant,
                Some(&receipt.task_id),
            )
        {
            return Err(Error::Deserialization(
                "agent service stop acknowledgement mismatch".into(),
            ));
        }
        Ok(stopped)
    }

    /// Observe exactly the retained job. This neither resumes nor invokes work.
    pub async fn agent_service_get_task(
        &self,
        receipt: &AgentServiceReceipt,
    ) -> Result<Task, Error> {
        if !valid_source(&receipt.source_context) {
            return Err(Error::Configuration(
                "invalid agent service source context".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}",
            segment(&receipt.agent)?,
            segment(&receipt.task_id)?
        );
        let response = self
            .add_auth(self.client.get(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(AGENT_SOURCE_CONTEXT_HEADER, &receipt.source_context)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let task = response_task(response).await?;
        if !task_matches(
            &task,
            &receipt.namespace,
            &receipt.tenant,
            Some(&receipt.task_id),
        ) {
            return Err(Error::Deserialization(
                "agent service task identity mismatch".into(),
            ));
        }
        Ok(task)
    }

    /// Continue an accepted local agent-service task using the exact retained
    /// source provenance. The response must already bind its task, context,
    /// and active challenge as returned by the paused Task.
    pub async fn agent_service_continue_task(
        &self,
        receipt: &AgentServiceReceipt,
        response: &TaskMessage,
    ) -> Result<Task, Error> {
        if !valid_source(&receipt.source_context) {
            return Err(Error::Configuration(
                "invalid agent service source context".into(),
            ));
        }
        let path = format!(
            "/a2a/agents/{}/v1/tasks/{}/message:send",
            segment(&receipt.agent)?,
            segment(&receipt.task_id)?
        );
        let wire = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(AGENT_SOURCE_CONTEXT_HEADER, &receipt.source_context)
            .json(&serde_json::json!({"message":response}))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        let task = response_task(wire).await?;
        if !task_matches(
            &task,
            &receipt.namespace,
            &receipt.tenant,
            Some(&receipt.task_id),
        ) {
            return Err(Error::Deserialization(
                "agent service task identity mismatch".into(),
            ));
        }
        Ok(task)
    }
}
