use super::*;

pub(super) fn parse_agent_a2a_result(data: &str, request_id: &Value) -> Result<Value, Error> {
    let response: Value = serde_json::from_str(data)
        .map_err(|error| Error::Deserialization(format!("invalid A2A SSE frame: {error}")))?;
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || response.get("id") != Some(request_id)
    {
        return Err(Error::Deserialization(
            "A2A SSE frame request identity mismatch".into(),
        ));
    }
    if let Some(error) = response.get("error") {
        return Err(Error::Api {
            code: error
                .get("code")
                .map_or_else(|| "A2A".into(), Value::to_string),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("A2A stream error")
                .into(),
            retryable: false,
        });
    }
    response
        .get("result")
        .filter(|result| result.is_object())
        .cloned()
        .ok_or_else(|| Error::Deserialization("A2A SSE frame has no object result".into()))
}

async fn agent_a2a_stream_response(
    response: reqwest::Response,
    request_id: Value,
    require_source: bool,
) -> Result<AgentServiceA2aStream, Error> {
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
            "agent service A2A stream version missing or unsupported".into(),
        ));
    }
    let source_context = if require_source {
        response
            .headers()
            .get(AGENT_SOURCE_CONTEXT_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    } else {
        None
    };
    if require_source && !source_context.as_deref().is_some_and(valid_source) {
        return Err(Error::Deserialization(
            "agent service admission source context missing or malformed".into(),
        ));
    }
    if !response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream"))
    {
        return Err(Error::Deserialization(
            response
                .text()
                .await
                .unwrap_or_else(|_| "agent service did not return an A2A SSE stream".into()),
        ));
    }
    let expected = request_id.clone();
    let parsed = crate::stream::sse_envelope_stream(response).filter_map(move |envelope| {
        let expected = expected.clone();
        async move {
            match envelope {
                Ok(crate::stream::SseEnvelope::Frame(frame)) => {
                    if frame.data.len() > 2 * 1024 * 1024 {
                        Some(Err(Error::Deserialization(
                            "A2A SSE frame exceeds 2 MiB".into(),
                        )))
                    } else {
                        Some(parse_agent_a2a_result(&frame.data, &expected))
                    }
                }
                Ok(crate::stream::SseEnvelope::KeepAlive) => None,
                Err(error) => Some(Err(error)),
            }
        }
    });
    let inner = parsed.scan(false, |terminated, item| {
        let output = if *terminated { None } else { Some(item) };
        if output.as_ref().is_some_and(Result::is_err) {
            *terminated = true;
        }
        futures::future::ready(output)
    });
    Ok(AgentServiceA2aStream {
        inner: Box::pin(inner),
        source_context,
        request_id,
    })
}

impl ActeonClient {
    /// Invoke one exact governed agent through official A2A streaming.
    /// The returned source context is host provenance and must be retained
    /// outside prompts if the caller will later observe or continue the Task.
    pub async fn agent_service_send_streaming_message(
        &self,
        agent: &str,
        message: &TaskMessage,
    ) -> Result<AgentServiceA2aStream, Error> {
        self.agent_service_send_streaming_message_inner(agent, message, None)
            .await
    }

    /// Stream a bounded descendant invocation under a verified parent context.
    pub async fn agent_service_send_streaming_message_with_parent(
        &self,
        agent: &str,
        message: &TaskMessage,
        parent: AgentServiceParent<'_>,
    ) -> Result<AgentServiceA2aStream, Error> {
        self.agent_service_send_streaming_message_inner(agent, message, Some(parent))
            .await
    }

    async fn agent_service_send_streaming_message_inner(
        &self,
        agent: &str,
        message: &TaskMessage,
        parent: Option<AgentServiceParent<'_>>,
    ) -> Result<AgentServiceA2aStream, Error> {
        let path = format!("/a2a/agents/{}", segment(agent)?);
        let request_id = serde_json::json!(format!("stream:{}", message.message_id));
        let mut request = self
            .add_auth(self.stream_client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(parent) = parent {
            if parent.permits.is_empty() {
                return Err(Error::Configuration(
                    "delegated agent service invocation requires permits".into(),
                ));
            }
            let context = serde_json::to_vec(parent.execution_context)
                .map_err(|error| Error::Configuration(error.to_string()))?;
            request = request
                .header(
                    AGENT_EXECUTION_CONTEXT_HEADER,
                    URL_SAFE_NO_PAD.encode(context),
                )
                .header(
                    EXECUTION_PERMITS_HEADER,
                    serde_json::to_string(parent.permits)
                        .map_err(|error| Error::Configuration(error.to_string()))?,
                );
        }
        let response = request
            .json(&serde_json::json!({
                "jsonrpc":"2.0", "id":request_id,
                "method":"SendStreamingMessage", "params":{"message":message}
            }))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        agent_a2a_stream_response(response, request_id, true).await
    }

    /// Subscribe to one retained governed Task through official A2A SSE.
    pub async fn agent_service_subscribe_task(
        &self,
        receipt: &AgentServiceReceipt,
    ) -> Result<AgentServiceA2aStream, Error> {
        if !valid_source(&receipt.source_context) {
            return Err(Error::Configuration(
                "invalid agent service source context".into(),
            ));
        }
        let path = format!("/a2a/agents/{}", segment(&receipt.agent)?);
        let request_id = serde_json::json!(format!("subscribe:{}", receipt.task_id));
        let response = self
            .add_auth(self.stream_client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(AGENT_SOURCE_CONTEXT_HEADER, &receipt.source_context)
            .json(&serde_json::json!({
                "jsonrpc":"2.0", "id":request_id,
                "method":"SubscribeToTask", "params":{"id":receipt.task_id}
            }))
            .send()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        agent_a2a_stream_response(response, request_id, false).await
    }

    /// Request cancellation through the official exact-agent A2A method.
    /// A returned nonterminal Task means the durable fence is active while
    /// provider finality remains pending; inspect `metadata.acteonCancellation`.
    pub async fn agent_service_cancel_task(
        &self,
        receipt: &AgentServiceReceipt,
    ) -> Result<Value, Error> {
        if !valid_source(&receipt.source_context) {
            return Err(Error::Configuration(
                "invalid agent service source context".into(),
            ));
        }
        let path = format!("/a2a/agents/{}", segment(&receipt.agent)?);
        let request_id = serde_json::json!(format!("cancel:{}", receipt.task_id));
        let response = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION)
            .header(AGENT_SOURCE_CONTEXT_HEADER, &receipt.source_context)
            .json(&serde_json::json!({
                "jsonrpc":"2.0", "id":request_id,
                "method":"CancelTask", "params":{"id":receipt.task_id}
            }))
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
                "agent service A2A response version missing or unsupported".into(),
            ));
        }
        let body = response
            .text()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        let task = parse_agent_a2a_result(&body, &request_id)?;
        if task.get("id").and_then(Value::as_str) != Some(receipt.task_id.as_str())
            || !task.get("status").is_some_and(Value::is_object)
        {
            return Err(Error::Deserialization(
                "agent service A2A cancellation task identity mismatch".into(),
            ));
        }
        Ok(task)
    }

    /// List Tasks owned by the current authenticated source for one exact
    /// governed agent. Supplying a receipt narrows visibility to that job and
    /// is required when the authenticated principal is itself an agent.
    pub async fn agent_service_list_tasks(
        &self,
        agent: &str,
        options: &AgentServiceListOptions,
        source: Option<&AgentServiceReceipt>,
    ) -> Result<AgentServiceTaskPage, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        if options
            .page_size
            .is_some_and(|value| !(1..=100).contains(&value))
            || options
                .page_token
                .as_ref()
                .is_some_and(|value| value.len() > 8192)
        {
            return Err(Error::Configuration(
                "invalid agent service ListTasks pagination".into(),
            ));
        }
        let path = format!("/a2a/agents/{}", segment(agent)?);
        let mut request = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION);
        if let Some(source) = source {
            if source.namespace != namespace
                || source.tenant != tenant
                || source.agent != agent
                || !valid_source(&source.source_context)
            {
                return Err(Error::Configuration(
                    "agent service ListTasks receipt does not match the route".into(),
                ));
            }
            request = request.header(AGENT_SOURCE_CONTEXT_HEADER, &source.source_context);
        }
        let request_id = serde_json::json!(format!("list:{agent}"));
        let mut params = serde_json::Map::new();
        if let Some(context_id) = &options.context_id {
            params.insert("contextId".into(), Value::String(context_id.clone()));
        }
        if let Some(status) = options.status {
            params.insert(
                "status".into(),
                Value::String(proto_task_state(status).into()),
            );
        }
        if let Some(page_size) = options.page_size {
            params.insert("pageSize".into(), Value::from(page_size));
        }
        if let Some(page_token) = &options.page_token {
            params.insert("pageToken".into(), Value::String(page_token.clone()));
        }
        if let Some(history_length) = options.history_length {
            if history_length > i32::MAX as u32 {
                return Err(Error::Configuration(
                    "historyLength must fit a signed 32-bit integer".into(),
                ));
            }
            params.insert("historyLength".into(), Value::from(history_length));
        }
        if let Some(after) = options.status_timestamp_after {
            params.insert("statusTimestampAfter".into(), serde_json::json!(after));
        }
        if options.include_artifacts {
            params.insert("includeArtifacts".into(), Value::Bool(true));
        }
        let response = request
            .json(&serde_json::json!({
                "jsonrpc":"2.0", "id":request_id,
                "method":"ListTasks", "params":params
            }))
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
                "agent service A2A response version missing or unsupported".into(),
            ));
        }
        let body = response
            .text()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        parse_agent_service_task_page(&parse_agent_a2a_result(&body, &request_id)?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn agent_service_push_rpc(
        &self,
        namespace: &str,
        tenant: &str,
        agent: &str,
        task_id: &str,
        method: &str,
        params: Value,
        source: Option<&AgentServiceReceipt>,
    ) -> Result<Value, Error> {
        let path = format!("/a2a/agents/{}", segment(agent)?);
        let mut request = self
            .add_auth(self.client.post(format!("{}{path}", self.base_url)))
            .header("a2a-version", A2A_PROTOCOL_VERSION);
        if let Some(source) = source {
            if source.namespace != namespace
                || source.tenant != tenant
                || source.agent != agent
                || source.task_id != task_id
                || !valid_source(&source.source_context)
            {
                return Err(Error::Configuration(
                    "agent service push receipt does not match the route or task".into(),
                ));
            }
            request = request.header(AGENT_SOURCE_CONTEXT_HEADER, &source.source_context);
        }
        let request_id = serde_json::json!(format!("push:{method}:{task_id}"));
        let response = request
            .json(&serde_json::json!({
                "jsonrpc":"2.0", "id":request_id, "method":method, "params":params
            }))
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
                "agent service A2A response version missing or unsupported".into(),
            ));
        }
        let body = response
            .text()
            .await
            .map_err(|error| Error::Connection(error.to_string()))?;
        parse_agent_a2a_result(&body, &request_id)
    }

    /// Create or update one official A2A push configuration. The configured
    /// credential must have operations-management authority.
    pub async fn agent_service_create_push_config(
        &self,
        agent: &str,
        task_id: &str,
        input: &AgentServicePushConfigInput,
        source: Option<&AgentServiceReceipt>,
    ) -> Result<AgentServicePushConfig, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        if task_id.is_empty()
            || input.url.is_empty()
            || input.token.as_ref().is_some_and(|token| token.len() > 4096)
            || input.authentication.as_ref().is_some_and(|authentication| {
                authentication.scheme.trim().is_empty()
                    || authentication.scheme.len() > 256
                    || authentication
                        .credentials
                        .as_ref()
                        .is_some_and(|credentials| credentials.len() > 4096)
            })
        {
            return Err(Error::Configuration(
                "agent service push configuration is invalid".into(),
            ));
        }
        let mut params =
            serde_json::to_value(input).map_err(|error| Error::Configuration(error.to_string()))?;
        params["taskId"] = Value::String(task_id.into());
        let result = self
            .agent_service_push_rpc(
                namespace,
                tenant,
                agent,
                task_id,
                "CreateTaskPushNotificationConfig",
                params,
                source,
            )
            .await?;
        parse_agent_service_push_config(&result, task_id, input.id.as_deref())
    }

    /// Read one exact-agent push configuration, including its secret material.
    pub async fn agent_service_get_push_config(
        &self,
        agent: &str,
        task_id: &str,
        config_id: &str,
        source: Option<&AgentServiceReceipt>,
    ) -> Result<AgentServicePushConfig, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        let result = self
            .agent_service_push_rpc(
                namespace,
                tenant,
                agent,
                task_id,
                "GetTaskPushNotificationConfig",
                serde_json::json!({"taskId":task_id,"id":config_id}),
                source,
            )
            .await?;
        parse_agent_service_push_config(&result, task_id, Some(config_id))
    }

    /// List exact-agent push configurations under the original task authority.
    #[allow(clippy::too_many_arguments)]
    pub async fn agent_service_list_push_configs(
        &self,
        agent: &str,
        task_id: &str,
        page_size: Option<u32>,
        page_token: Option<&str>,
        source: Option<&AgentServiceReceipt>,
    ) -> Result<AgentServicePushConfigPage, Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        if page_size.is_some_and(|size| !(1..=100).contains(&size))
            || page_token.is_some_and(|token| token.len() > 8192)
        {
            return Err(Error::Configuration(
                "invalid agent service push pagination".into(),
            ));
        }
        let mut params = serde_json::json!({"taskId":task_id});
        if let Some(size) = page_size {
            params["pageSize"] = Value::from(size);
        }
        if let Some(token) = page_token {
            params["pageToken"] = Value::String(token.into());
        }
        let result = self
            .agent_service_push_rpc(
                namespace,
                tenant,
                agent,
                task_id,
                "ListTaskPushNotificationConfigs",
                params,
                source,
            )
            .await?;
        parse_agent_service_push_page(&result, task_id)
    }

    /// Delete one exact-agent push configuration. Repeating a successful
    /// delete is idempotent at the protocol boundary.
    pub async fn agent_service_delete_push_config(
        &self,
        agent: &str,
        task_id: &str,
        config_id: &str,
        source: Option<&AgentServiceReceipt>,
    ) -> Result<(), Error> {
        let scope = self.identity().await?.scope;
        let namespace = scope.namespace.as_str();
        let tenant = scope.tenant.as_str();
        let result = self
            .agent_service_push_rpc(
                namespace,
                tenant,
                agent,
                task_id,
                "DeleteTaskPushNotificationConfig",
                serde_json::json!({"taskId":task_id,"id":config_id}),
                source,
            )
            .await?;
        if result.as_object().is_none_or(|object| !object.is_empty()) {
            return Err(Error::Deserialization(
                "agent service A2A delete result is invalid".into(),
            ));
        }
        Ok(())
    }
}
