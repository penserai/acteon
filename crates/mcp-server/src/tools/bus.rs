use rmcp::{
    ErrorData as McpError,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock as Content},
    tool, tool_router,
};

use crate::server::ActeonMcpServer;

use super::helpers::{mcp_err, ok_or_err, required_resource_id};
use super::params::{
    BusStreamParams, BusToolCallParams, ManageBusAgentsParams, ManageBusApprovalsParams,
    ManageBusConversationsParams, ManageBusSchemasParams, ManageBusSubscriptionsParams,
    ManageBusTopicsParams,
};

#[tool_router(router = bus_tool_router, vis = "pub(super)")]
impl ActeonMcpServer {
    // ---------------------------------------------------------------------
    // Agentic bus tools
    // ---------------------------------------------------------------------

    /// Manage bus topics (list/create/delete/publish).
    #[tool(
        description = "Manage agentic bus topics. Actions: list (credential context), create (data = CreateBusTopic), delete (kafka_name required), publish (data = PublishBusMessage)."
    )]
    async fn manage_bus_topics(
        &self,
        Parameters(p): Parameters<ManageBusTopicsParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{BusTopicFilter, CreateBusTopic, PublishBusMessage};
        let client = self.ops.client();
        match p.action.as_str() {
            "list" => {
                let filter = BusTopicFilter {};
                ok_or_err(client.list_bus_topics(&filter).await)
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req: CreateBusTopic = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.create_bus_topic(&req).await)
            }
            "delete" => {
                let name = p
                    .kafka_name
                    .as_deref()
                    .ok_or_else(|| mcp_err("'kafka_name' is required for delete"))?;
                match client.delete_bus_topic(name).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Topic '{name}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "publish" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for publish"))?;
                let req: PublishBusMessage = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.publish_message(&req).await)
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, create, delete, publish"
            ))])),
        }
    }

    /// Manage bus subscriptions (list/create/delete/lag/ack).
    #[tool(
        description = "Manage agentic bus subscriptions. Actions: list (filter by topic), create (data = CreateSubscription), delete (id), lag (id), ack (id+partition+offset). Ack performs a full broker round-trip — use for end-of-batch checkpoints, not per-record."
    )]
    async fn manage_bus_subscriptions(
        &self,
        Parameters(p): Parameters<ManageBusSubscriptionsParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{AckOffset, BusSubscriptionFilter, CreateSubscription};
        let client = self.ops.client();
        match p.action.as_str() {
            "list" => {
                let filter = BusSubscriptionFilter { topic: p.topic };
                ok_or_err(client.list_bus_subscriptions(&filter).await)
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req: CreateSubscription = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.create_bus_subscription(&req).await)
            }
            "delete" => {
                let id = required_resource_id(p.id.as_ref(), "delete")?;
                match client.delete_bus_subscription(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Subscription '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "lag" => {
                let id = required_resource_id(p.id.as_ref(), "lag")?;
                ok_or_err(client.get_bus_lag(id).await)
            }
            "ack" => {
                let id = required_resource_id(p.id.as_ref(), "ack")?;
                let partition = p
                    .partition
                    .ok_or_else(|| mcp_err("'partition' is required for ack"))?;
                let offset = p
                    .offset
                    .ok_or_else(|| mcp_err("'offset' is required for ack"))?;
                match client
                    .ack_bus_subscription(id, AckOffset { partition, offset })
                    .await
                {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Offset committed: subscription '{id}' partition {partition} offset {offset}"
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, create, delete, lag, ack"
            ))])),
        }
    }

    /// Manage JSON Schemas and topic-schema bindings.
    #[tool(
        description = "Manage agentic bus JSON Schemas. Actions: list (filter by subject + latest_only), versions (subject), get (subject+version, version may be 'latest' or a number), register (data = RegisterBusSchema), delete (subject+version numeric), bind (topic+subject+version), unbind (topic)."
    )]
    async fn manage_bus_schemas(
        &self,
        Parameters(p): Parameters<ManageBusSchemasParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{BusSchemaFilter, RegisterBusSchema};
        let client = self.ops.client();
        match p.action.as_str() {
            "list" => {
                let filter = BusSchemaFilter {
                    subject: p.subject,
                    latest_only: p.latest_only.unwrap_or(false),
                };
                ok_or_err(client.list_bus_schemas(&filter).await)
            }
            "versions" => {
                let subject = required_resource_id(p.subject.as_ref(), "versions")?;
                ok_or_err(client.get_bus_schema_versions(subject).await)
            }
            "get" => {
                let subject = required_resource_id(p.subject.as_ref(), "get")?;
                let version = match p.version.as_ref() {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(serde_json::Value::Number(n)) => n.to_string(),
                    Some(_) | None => "latest".to_string(),
                };
                ok_or_err(client.get_bus_schema(subject, &version).await)
            }
            "register" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for register"))?;
                let req: RegisterBusSchema = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.register_bus_schema(&req).await)
            }
            "delete" => {
                let subject = required_resource_id(p.subject.as_ref(), "delete")?;
                let version = p
                    .version
                    .as_ref()
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| mcp_err("numeric 'version' is required for delete"))?;
                let v =
                    i32::try_from(version).map_err(|_| mcp_err("'version' out of i32 range"))?;
                match client.delete_bus_schema(subject, v).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Schema '{subject}' v{v} deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "bind" => {
                let topic = required_resource_id(p.topic.as_ref(), "bind")?;
                let subject = p
                    .subject
                    .as_deref()
                    .ok_or_else(|| mcp_err("'subject' is required for bind"))?;
                let version = p
                    .version
                    .as_ref()
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| mcp_err("numeric 'version' is required for bind"))?;
                let v =
                    i32::try_from(version).map_err(|_| mcp_err("'version' out of i32 range"))?;
                ok_or_err(client.bind_topic_schema(topic, subject, v).await)
            }
            "unbind" => {
                let topic = required_resource_id(p.topic.as_ref(), "unbind")?;
                match client.unbind_topic_schema(topic).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Topic '{topic}' schema binding removed."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, versions, get, register, delete, bind, unbind"
            ))])),
        }
    }

    /// Manage agents (list/get/register/update/delete/heartbeat/send).
    #[tool(
        description = "Manage agentic bus agents. Actions: list (filter by capability/status), get (agent_id), register (data = RegisterBusAgent), update (agent_id, data = UpdateBusAgent), delete (agent_id), heartbeat (agent_id), send (agent_id, data = SendToBusAgent)."
    )]
    async fn manage_bus_agents(
        &self,
        Parameters(p): Parameters<ManageBusAgentsParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{
            BusAgentFilter, RegisterBusAgent, SendToBusAgent, UpdateBusAgent,
        };
        let client = self.ops.client();
        match p.action.as_str() {
            "list" => {
                let filter = BusAgentFilter {
                    capability: p.capability,
                    status: p.status,
                    // MCP params don't surface admin-state yet;
                    // add it to ManageBusAgentsParams in a
                    // follow-up if MCP-driven moderation needs it.
                    admin_state: None,
                };
                ok_or_err(client.list_bus_agents(&filter).await)
            }
            "get" => {
                let id = required_resource_id(p.agent_id.as_ref(), "get")?;
                ok_or_err(client.get_bus_agent(id).await)
            }
            "register" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for register"))?;
                let req: RegisterBusAgent = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.register_bus_agent(&req).await)
            }
            "update" => {
                let id = required_resource_id(p.agent_id.as_ref(), "update")?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let req: UpdateBusAgent = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.update_bus_agent(id, &req).await)
            }
            "delete" => {
                let id = required_resource_id(p.agent_id.as_ref(), "delete")?;
                match client.delete_bus_agent(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Agent '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "heartbeat" => {
                let id = required_resource_id(p.agent_id.as_ref(), "heartbeat")?;
                ok_or_err(client.heartbeat_bus_agent(id).await)
            }
            "send" => {
                let id = required_resource_id(p.agent_id.as_ref(), "send")?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for send"))?;
                let req: SendToBusAgent = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.send_to_bus_agent(id, &req).await)
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, register, update, delete, heartbeat, send"
            ))])),
        }
    }

    /// Manage conversations (list/get/create/update/delete/transition/append/replay).
    #[tool(
        description = "Manage agentic bus conversations. Actions: list (filter by state/participant), get/update/delete/transition/append/replay (conversation_id), create (data = RegisterBusConversation), update (data = UpdateBusConversation), transition (transition: resolve/reopen/archive), append (data = AppendBusConversationMessage), replay (data = ReplayBusConversationParams; cursor and limit recommended)."
    )]
    async fn manage_bus_conversations(
        &self,
        Parameters(p): Parameters<ManageBusConversationsParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{
            AppendBusConversationMessage, BusConversationFilter, BusConversationTransition,
            RegisterBusConversation, ReplayBusConversationParams, UpdateBusConversation,
        };
        let client = self.ops.client();
        match p.action.as_str() {
            "list" => {
                let filter = BusConversationFilter {
                    state: p.state,
                    participant: p.participant,
                };
                ok_or_err(client.list_bus_conversations(&filter).await)
            }
            "get" => {
                let id = required_resource_id(p.conversation_id.as_ref(), "get")?;
                ok_or_err(client.get_bus_conversation(id).await)
            }
            "create" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for create"))?;
                let req: RegisterBusConversation = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.register_bus_conversation(&req).await)
            }
            "update" => {
                let id = required_resource_id(p.conversation_id.as_ref(), "update")?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for update"))?;
                let req: UpdateBusConversation = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.update_bus_conversation(id, &req).await)
            }
            "delete" => {
                let id = required_resource_id(p.conversation_id.as_ref(), "delete")?;
                match client.delete_bus_conversation(id).await {
                    Ok(()) => Ok(CallToolResult::success(vec![Content::text(format!(
                        "Conversation '{id}' deleted."
                    ))])),
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "transition" => {
                let id = required_resource_id(p.conversation_id.as_ref(), "transition")?;
                let transition = match p.transition.as_deref() {
                    Some("resolve") => BusConversationTransition::Resolve,
                    Some("reopen") => BusConversationTransition::Reopen,
                    Some("archive") => BusConversationTransition::Archive,
                    Some(other) => {
                        return Err(mcp_err(format!(
                            "unknown transition '{other}'. Valid: resolve, reopen, archive"
                        )));
                    }
                    None => {
                        return Err(mcp_err("'transition' is required for transition action"));
                    }
                };
                ok_or_err(client.transition_bus_conversation(id, transition).await)
            }
            "append" => {
                let id = required_resource_id(p.conversation_id.as_ref(), "append")?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for append"))?;
                let req: AppendBusConversationMessage = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.append_bus_conversation_message(id, &req).await)
            }
            "replay" => {
                let id = required_resource_id(p.conversation_id.as_ref(), "replay")?;
                let params: ReplayBusConversationParams = match p.data {
                    Some(d) => serde_json::from_value(d)
                        .map_err(|e| mcp_err(format!("invalid data: {e}")))?,
                    None => ReplayBusConversationParams::default(),
                };
                ok_or_err(client.replay_bus_conversation_messages(id, &params).await)
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, create, update, delete, transition, append, replay"
            ))])),
        }
    }

    /// Post and look up tool-call envelopes.
    #[tool(
        description = "Post and look up agentic-bus tool-call envelopes. Actions: post (conversation_id, data = PostBusToolCall — set require_approval=true to gate behind HITL approval), post_result (conversation_id, data = PostBusToolResult), lookup (call_id+conversation_id; pass cursor from the post receipt and timeout_ms <= 30000 for reliable matches)."
    )]
    async fn bus_tool_call(
        &self,
        Parameters(p): Parameters<BusToolCallParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{
            BusToolResultLookupParams, PostBusToolCall, PostBusToolCallOutcome, PostBusToolResult,
        };
        let client = self.ops.client();
        match p.action.as_str() {
            "post" => {
                let conversation_id = p
                    .conversation_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'conversation_id' is required for post"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for post"))?;
                let req: PostBusToolCall = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                match client.post_bus_tool_call(conversation_id, &req).await {
                    Ok(PostBusToolCallOutcome::Produced(receipt)) => {
                        let body = serde_json::json!({
                            "outcome": "produced",
                            "receipt": receipt,
                        });
                        ok_or_err::<_, acteon_ops::acteon_client::Error>(Ok(body))
                    }
                    Ok(PostBusToolCallOutcome::Parked(parked)) => {
                        let body = serde_json::json!({
                            "outcome": "parked",
                            "approval": parked,
                        });
                        ok_or_err::<_, acteon_ops::acteon_client::Error>(Ok(body))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
                }
            }
            "post_result" => {
                let conversation_id = p
                    .conversation_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'conversation_id' is required for post_result"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for post_result"))?;
                let req: PostBusToolResult = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.post_bus_tool_result(conversation_id, &req).await)
            }
            "lookup" => {
                let call_id = p
                    .call_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'call_id' is required for lookup"))?;
                let conversation_id = p
                    .conversation_id
                    .ok_or_else(|| mcp_err("'conversation_id' is required for lookup"))?;
                let params = BusToolResultLookupParams {
                    conversation_id,
                    cursor: p.cursor,
                    timeout_ms: p.timeout_ms,
                };
                ok_or_err(client.lookup_bus_tool_result(call_id, &params).await)
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: post, post_result, lookup"
            ))])),
        }
    }

    /// Stream-chunk envelopes and SSE consume URLs.
    #[tool(
        description = "Drive bus streaming envelopes. Actions: chunk (data = PostBusStreamChunk), end (data = PostBusStreamEnd), consume_url (stream_id required; returns the SSE URL for tailing — pipe into curl -N --header 'accept: text/event-stream' or any EventSource client)."
    )]
    async fn bus_stream(
        &self,
        Parameters(p): Parameters<BusStreamParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{PostBusStreamChunk, PostBusStreamEnd};
        let client = self.ops.client();
        match p.action.as_str() {
            "chunk" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for chunk"))?;
                let req: PostBusStreamChunk = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.post_bus_stream_chunk(&p.conversation_id, &req).await)
            }
            "end" => {
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for end"))?;
                let req: PostBusStreamEnd = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.post_bus_stream_end(&p.conversation_id, &req).await)
            }
            "consume_url" => {
                let stream_id = p
                    .stream_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'stream_id' is required for consume_url"))?;
                let url = client.bus_stream_consume_url(&p.conversation_id, stream_id);
                Ok(CallToolResult::success(vec![Content::text(url)]))
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: chunk, end, consume_url"
            ))])),
        }
    }

    /// Manage HITL pre-publish approvals (list/get/approve/reject).
    #[tool(
        description = "Manage agentic-bus HITL approvals. Actions: list (optional status filter pending/approved/rejected/expired and conversation_id), get (approval_id), approve (approval_id, data = BusApprovalDecisionRequest with decided_by + optional decision_note), reject (approval_id, data = BusApprovalDecisionRequest)."
    )]
    async fn manage_bus_approvals(
        &self,
        Parameters(p): Parameters<ManageBusApprovalsParams>,
    ) -> Result<CallToolResult, McpError> {
        use acteon_ops::acteon_client::{
            BusApprovalDecisionRequest, BusApprovalStatus, ListBusApprovalsParams,
        };
        let client = self.ops.client();
        match p.action.as_str() {
            "list" => {
                let status = match p.status.as_deref() {
                    None => None,
                    Some("pending") => Some(BusApprovalStatus::Pending),
                    Some("approved") => Some(BusApprovalStatus::Approved),
                    Some("rejected") => Some(BusApprovalStatus::Rejected),
                    Some("expired") => Some(BusApprovalStatus::Expired),
                    Some(other) => {
                        return Err(mcp_err(format!(
                            "unknown status '{other}'. Valid: pending, approved, rejected, expired"
                        )));
                    }
                };
                let params = ListBusApprovalsParams {
                    status,
                    conversation_id: p.conversation_id,
                };
                ok_or_err(client.list_bus_approvals(&params).await)
            }
            "get" => {
                let id = p
                    .approval_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'approval_id' is required for get"))?;
                ok_or_err(client.get_bus_approval(id).await)
            }
            "approve" => {
                let id = p
                    .approval_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'approval_id' is required for approve"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for approve"))?;
                let req: BusApprovalDecisionRequest = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.approve_bus_approval(id, &req).await)
            }
            "reject" => {
                let id = p
                    .approval_id
                    .as_deref()
                    .ok_or_else(|| mcp_err("'approval_id' is required for reject"))?;
                let data = p
                    .data
                    .ok_or_else(|| mcp_err("'data' is required for reject"))?;
                let req: BusApprovalDecisionRequest = serde_json::from_value(data)
                    .map_err(|e| mcp_err(format!("invalid data: {e}")))?;
                ok_or_err(client.reject_bus_approval(id, &req).await)
            }
            other => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown action: {other}. Valid: list, get, approve, reject"
            ))])),
        }
    }
}
