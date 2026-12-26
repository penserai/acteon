//! Client helpers for the agentic bus surface.
//!
//! Wraps the full HTTP surface (topics, subscriptions, schemas, agents,
//! conversations, tool-calls, streams, approvals) plus typed SSE
//! consumers for `/v1/bus/subscribe/{id}` (consume a subscription) and
//! `/v1/bus/streams/.../{stream_id}` (tail a single stream).

#![allow(clippy::wildcard_imports)]

mod consumer;
mod dto;
mod sessions;

#[cfg(test)]
mod consumer_tests;

pub use consumer::*;
use dto::map_error;
pub use dto::*;
pub use sessions::*;

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::task::{Context, Poll};

use chrono::{DateTime, Utc};
use futures::stream::{Stream, StreamExt};
use percent_encoding::{AsciiSet, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use crate::dispatch::ErrorResponse;
use crate::stream::{SseEnvelope, sse_envelope_stream};
use crate::{ActeonClient, Error};

const PATH_SEGMENT: &AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encode_segment(s: &str) -> String {
    if matches!(s, "." | "..") {
        // Percent-encode dots so dot-segments cannot traverse paths.
        return s.replace('.', "%2E");
    }
    utf8_percent_encode(s, PATH_SEGMENT).to_string()
}

impl ActeonClient {
    /// Create a bus topic (persists in Acteon state and creates the
    /// backing Kafka topic).
    pub async fn create_bus_topic(&self, req: &CreateBusTopic) -> Result<BusTopic, Error> {
        let url = format!("{}/v1/bus/topics", self.base_url);
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusTopic>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// List bus topics.
    pub async fn list_bus_topics(
        &self,
        filter: &BusTopicFilter,
    ) -> Result<ListBusTopicsResponse, Error> {
        let url = format!("{}/v1/bus/topics", self.base_url);
        let resp = self
            .add_auth(self.client.get(&url))
            .query(filter)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusTopicsResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Delete a bus topic by Kafka name (`namespace.tenant.name`).
    pub async fn delete_bus_topic(&self, kafka_name: &str) -> Result<(), Error> {
        let encoded = encode_segment(kafka_name);
        let url = format!("{}/v1/bus/topics/{encoded}", self.base_url);
        let resp = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NO_CONTENT || status == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Publish a single message to a bus topic.
    pub async fn publish_message(&self, msg: &PublishBusMessage) -> Result<PublishReceipt, Error> {
        let url = format!("{}/v1/bus/publish", self.base_url);
        let resp = self
            .add_auth(self.client.post(&url))
            .json(msg)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<PublishReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    // ---------------- Phase 2 subscription helpers ----------------

    /// Create a durable subscription (Kafka consumer group).
    pub async fn create_bus_subscription(
        &self,
        req: &CreateSubscription,
    ) -> Result<BusSubscription, Error> {
        let url = format!("{}/v1/bus/subscriptions", self.base_url);
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusSubscription>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// List durable subscriptions.
    pub async fn list_bus_subscriptions(
        &self,
        filter: &BusSubscriptionFilter,
    ) -> Result<ListBusSubscriptionsResponse, Error> {
        let url = format!("{}/v1/bus/subscriptions", self.base_url);
        let resp = self
            .add_auth(self.client.get(&url))
            .query(filter)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusSubscriptionsResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Delete a subscription. The `(id)` triple
    /// is used for an O(1) state-store lookup — no cross-tenant scan.
    pub async fn delete_bus_subscription(&self, id: &str) -> Result<(), Error> {
        let url = self.subscription_url(id, None);
        let resp = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NO_CONTENT || status == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Commit an offset on behalf of a subscription's consumer group.
    ///
    /// **Performance warning**: this endpoint performs a full Kafka
    /// JoinGroup/SyncGroup round-trip on each call (hundreds of
    /// milliseconds on a warm broker). It is **not** suitable for
    /// per-record acks in a high-throughput workload — use it for
    /// end-of-batch checkpoints only. A future phase introduces a
    /// stateful subscription registry that collapses this overhead
    /// to microseconds.
    pub async fn ack_bus_subscription(&self, id: &str, position: AckOffset) -> Result<(), Error> {
        let url = self.subscription_url(id, Some("ack"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(&position)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Report per-partition lag for a subscription's consumer group.
    pub async fn get_bus_lag(&self, id: &str) -> Result<BusLag, Error> {
        let url = self.subscription_url(id, Some("lag"));
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusLag>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Route a failed record to the subscription's configured dead-letter
    /// topic.
    pub async fn deadletter_bus_message(
        &self,
        id: &str,
        req: &DeadLetterRequest,
    ) -> Result<DeadLetterReceipt, Error> {
        let url = self.subscription_url(id, Some("deadletter"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<DeadLetterReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    fn subscription_url(&self, id: &str, suffix: Option<&str>) -> String {
        let i = encode_segment(id);
        match suffix {
            Some(s) => format!("{}/v1/bus/subscriptions/{i}/{s}", self.base_url),
            None => format!("{}/v1/bus/subscriptions/{i}", self.base_url),
        }
    }

    // ----- Phase 3: schemas + topic-schema binding -----

    /// Register a new version of a schema subject. The server allocates
    /// the next monotonic version and returns the registered schema.
    pub async fn register_bus_schema(&self, req: &RegisterBusSchema) -> Result<BusSchema, Error> {
        let url = format!("{}/v1/bus/schemas", self.base_url);
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusSchema>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// List schemas, optionally filtered by subject within the credential context.
    /// When `latest_only` is true, returns only the latest version per
    /// subject.
    pub async fn list_bus_schemas(
        &self,
        filter: &BusSchemaFilter,
    ) -> Result<ListBusSchemasResponse, Error> {
        let url = format!("{}/v1/bus/schemas", self.base_url);
        let resp = self
            .add_auth(self.client.get(&url))
            .query(filter)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusSchemasResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Fetch every version of a subject, ordered oldest-to-newest.
    pub async fn get_bus_schema_versions(
        &self,
        subject: &str,
    ) -> Result<ListBusSchemasResponse, Error> {
        let url = self.schema_subject_url(subject);
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusSchemasResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Fetch a specific schema version. Pass `"latest"` for the most
    /// recent; any numeric string is parsed as a version number.
    pub async fn get_bus_schema(&self, subject: &str, version: &str) -> Result<BusSchema, Error> {
        let url = self.schema_version_url(subject, version);
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusSchema>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Delete a schema version. Fails with 409 if any topic currently
    /// pins this version.
    pub async fn delete_bus_schema(&self, subject: &str, version: i32) -> Result<(), Error> {
        let url = self.schema_version_url(subject, &version.to_string());
        let resp = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Bind a topic to a schema subject + version. The server
    /// validates every subsequent publish against this binding.
    pub async fn bind_topic_schema(
        &self,
        topic_name: &str,
        subject: &str,
        version: i32,
    ) -> Result<BindTopicSchemaResponse, Error> {
        let url = self.topic_schema_url(topic_name);
        let req = BindTopicSchemaRequest {
            subject: subject.to_string(),
            version,
        };
        let resp = self
            .add_auth(self.client.put(&url))
            .json(&req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BindTopicSchemaResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Drop a topic's schema binding. Publishes after this skip
    /// validation.
    pub async fn unbind_topic_schema(&self, topic_name: &str) -> Result<(), Error> {
        let url = self.topic_schema_url(topic_name);
        let resp = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Convenience: serialize a typed value and publish it. Pair with
    /// a schema-bound topic for end-to-end type safety.
    pub async fn publish_typed<T: serde::Serialize>(
        &self,
        req: &PublishTyped<'_, T>,
    ) -> Result<PublishReceipt, Error> {
        let payload =
            serde_json::to_value(req.value).map_err(|e| Error::Deserialization(e.to_string()))?;
        let msg = PublishBusMessage {
            topic: req.topic.map(str::to_string),

            name: req.name.map(str::to_string),
            key: req.key.map(str::to_string),
            payload,
            headers: req.headers.clone(),
        };
        self.publish_message(&msg).await
    }

    fn schema_subject_url(&self, subject: &str) -> String {
        format!(
            "{}/v1/bus/schemas/{}",
            self.base_url,
            encode_segment(subject)
        )
    }

    fn schema_version_url(&self, subject: &str, version: &str) -> String {
        format!(
            "{}/v1/bus/schemas/{}/{}",
            self.base_url,
            encode_segment(subject),
            encode_segment(version)
        )
    }

    fn topic_schema_url(&self, topic_name: &str) -> String {
        format!(
            "{}/v1/bus/topics/{}/schema",
            self.base_url,
            encode_segment(topic_name)
        )
    }

    // ----- Phase 4: agents -----

    /// Register an agent. First agent in a `(namespace, tenant)`
    /// causes the shared inbox topic `{ns}.{tenant}.agents-inbox` to
    /// be auto-created.
    pub async fn register_bus_agent(&self, req: &RegisterBusAgent) -> Result<BusAgent, Error> {
        let url = format!("{}/v1/bus/agents", self.base_url);
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusAgent>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// List agents, optionally filtered by capability/status within the credential context.
    pub async fn list_bus_agents(
        &self,
        filter: &BusAgentFilter,
    ) -> Result<ListBusAgentsResponse, Error> {
        let url = format!("{}/v1/bus/agents", self.base_url);
        let resp = self
            .add_auth(self.client.get(&url))
            .query(filter)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusAgentsResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Fetch a single agent record.
    pub async fn get_bus_agent(&self, agent_id: &str) -> Result<BusAgent, Error> {
        let url = self.agent_url(agent_id, None);
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusAgent>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Patch-style update of the mutable fields on an agent record.
    pub async fn update_bus_agent(
        &self,
        agent_id: &str,
        req: &UpdateBusAgent,
    ) -> Result<BusAgent, Error> {
        let url = self.agent_url(agent_id, None);
        let resp = self
            .add_auth(self.client.put(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusAgent>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Delete an agent record. The shared inbox topic is left in
    /// place — other agents in the tenant may still need it.
    pub async fn delete_bus_agent(&self, agent_id: &str) -> Result<(), Error> {
        let url = self.agent_url(agent_id, None);
        let resp = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Set the operator admin state on an agent (active / suspended
    /// / banned). Returns the updated agent row.
    ///
    /// Requires the standard `ManageAgent` permission on the
    /// `(namespace, tenant)`. The server returns 400 if `expires_at`
    /// is set on anything other than `suspended`.
    pub async fn set_bus_agent_admin_state(
        &self,
        agent_id: &str,
        req: &SetBusAgentAdminState,
    ) -> Result<BusAgent, Error> {
        let url = self.agent_url(agent_id, Some("admin-state"));
        let resp = self
            .add_auth(self.client.put(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusAgent>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Record a heartbeat. Agents typically call this once per
    /// `heartbeat_ttl_ms / 3` to stay `Online`.
    pub async fn heartbeat_bus_agent(&self, agent_id: &str) -> Result<BusAgentHeartbeat, Error> {
        let url = self.agent_url(agent_id, Some("heartbeat"));
        let resp = self
            .add_auth(self.client.post(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusAgentHeartbeat>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Deliver a message to the agent's inbox. Keyed by `agent_id` so
    /// Kafka routes to a stable partition per agent.
    pub async fn send_to_bus_agent(
        &self,
        agent_id: &str,
        req: &SendToBusAgent,
    ) -> Result<BusAgentSendReceipt, Error> {
        let url = self.agent_url(agent_id, Some("send"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusAgentSendReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    fn agent_url(&self, agent_id: &str, suffix: Option<&str>) -> String {
        let a = encode_segment(agent_id);
        match suffix {
            Some(s) => format!("{}/v1/bus/agents/{a}/{s}", self.base_url),
            None => format!("{}/v1/bus/agents/{a}", self.base_url),
        }
    }

    // ----- Phase 5: conversations -----

    /// Register a conversation. First conversation in a `(namespace,
    /// tenant)` causes the shared events topic
    /// `{ns}.{tenant}.conversations-events` to be auto-created.
    pub async fn register_bus_conversation(
        &self,
        req: &RegisterBusConversation,
    ) -> Result<BusConversation, Error> {
        let url = format!("{}/v1/bus/conversations", self.base_url);
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusConversation>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// List conversations, optionally filtered by state/participant within the credential context.
    pub async fn list_bus_conversations(
        &self,
        filter: &BusConversationFilter,
    ) -> Result<ListBusConversationsResponse, Error> {
        let url = format!("{}/v1/bus/conversations", self.base_url);
        let resp = self
            .add_auth(self.client.get(&url))
            .query(filter)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusConversationsResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Fetch a single conversation record.
    pub async fn get_bus_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<BusConversation, Error> {
        let url = self.conversation_url(conversation_id, None);
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusConversation>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Patch-style update of mutable fields. State transitions go
    /// through [`Self::transition_bus_conversation`] instead.
    pub async fn update_bus_conversation(
        &self,
        conversation_id: &str,
        req: &UpdateBusConversation,
    ) -> Result<BusConversation, Error> {
        let url = self.conversation_url(conversation_id, None);
        let resp = self
            .add_auth(self.client.put(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusConversation>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Delete a conversation record. The shared events topic is
    /// preserved — other conversations in the tenant share it.
    pub async fn delete_bus_conversation(&self, conversation_id: &str) -> Result<(), Error> {
        let url = self.conversation_url(conversation_id, None);
        let resp = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Drive the conversation through its state machine. Server
    /// returns 409 if the requested transition is illegal for the
    /// current state.
    pub async fn transition_bus_conversation(
        &self,
        conversation_id: &str,
        transition: BusConversationTransition,
    ) -> Result<BusConversation, Error> {
        let url = self.conversation_url(conversation_id, Some("transition"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(&serde_json::json!({ "transition": transition }))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusConversation>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Append a message to the conversation thread. Keyed by
    /// `conversation_id` so Kafka routes all messages for this thread
    /// to a stable partition (per-thread FIFO).
    pub async fn append_bus_conversation_message(
        &self,
        conversation_id: &str,
        req: &AppendBusConversationMessage,
    ) -> Result<BusConversationAppendReceipt, Error> {
        let url = self.conversation_url(conversation_id, Some("messages"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusConversationAppendReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Replay the message history for a conversation. The server
    /// reads from the shared events topic and filters on the
    /// server-stamped `acteon.conversation.id` header.
    pub async fn replay_bus_conversation_messages(
        &self,
        conversation_id: &str,
        params: &ReplayBusConversationParams,
    ) -> Result<BusConversationReplay, Error> {
        let url = self.conversation_url(conversation_id, Some("messages"));
        let resp = self
            .add_auth(self.client.get(&url))
            .query(params)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusConversationReplay>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    fn conversation_url(&self, conversation_id: &str, suffix: Option<&str>) -> String {
        let c = encode_segment(conversation_id);
        match suffix {
            Some(s) => format!("{}/v1/bus/conversations/{c}/{s}", self.base_url),
            None => format!("{}/v1/bus/conversations/{c}", self.base_url),
        }
    }

    // ----- Phase 6a: tool-call envelopes -----

    /// Append a tool-call envelope to a conversation. The bus stamps
    /// `acteon.envelope.kind = tool_call`, `acteon.tool.call_id`,
    /// `acteon.correlation_id`, and `acteon.reply_to` headers so
    /// subscribers can route on the call without parsing the payload.
    pub async fn post_bus_tool_call(
        &self,
        conversation_id: &str,
        req: &PostBusToolCall,
    ) -> Result<PostBusToolCallOutcome, Error> {
        let url = self.conversation_url(conversation_id, Some("tool-calls"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(map_error(resp).await);
        }
        // 202 → parked approval; 200 → produced. The server uses the
        // `require_approval` flag on the request to choose; the
        // status code is the load-bearing distinction here.
        if status == reqwest::StatusCode::ACCEPTED {
            resp.json::<BusApprovalParkedReceipt>()
                .await
                .map(PostBusToolCallOutcome::Parked)
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            resp.json::<BusToolEnvelopeReceipt>()
                .await
                .map(PostBusToolCallOutcome::Produced)
                .map_err(|e| Error::Deserialization(e.to_string()))
        }
    }

    /// Append a tool-result envelope. Carries the originating
    /// `call_id` so consumers (and `lookup_bus_tool_result`) can match
    /// it to the call.
    pub async fn post_bus_tool_result(
        &self,
        conversation_id: &str,
        req: &PostBusToolResult,
    ) -> Result<BusToolEnvelopeReceipt, Error> {
        let url = self.conversation_url(conversation_id, Some("tool-results"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusToolEnvelopeReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Wait for a tool result matching `call_id`. The server scans
    /// the events topic with a `timeout_ms` budget (default 5000ms,
    /// max 30000ms). Use `params.conversation_id` if the result is
    /// expected to land in a different conversation than the call
    /// (`reply_to` pattern).
    pub async fn lookup_bus_tool_result(
        &self,
        call_id: &str,
        params: &BusToolResultLookupParams,
    ) -> Result<BusToolResultLookup, Error> {
        let url = format!(
            "{}/v1/bus/tool-calls/{}/result",
            self.base_url,
            encode_segment(call_id),
        );
        let resp = self
            .add_auth(self.client.get(&url))
            .query(params)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusToolResultLookup>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Post a tool call and wait for its matching result on the same
    /// conversation. Wires the receipt's `cursor` directly into the
    /// lookup so the scan starts strictly *after* the call was
    /// produced — avoiding the race where the result lands between
    /// the post and a separate lookup, and the busy-cluster path
    /// where a cursor-less lookup defaults to scanning from the
    /// topic tail.
    ///
    /// Use this for the common request/response pattern. For
    /// `reply_to`-routed flows where the result lands in a different
    /// conversation, call [`Self::post_bus_tool_call`] then
    /// [`Self::lookup_bus_tool_result`] explicitly.
    pub async fn post_bus_tool_call_and_wait(
        &self,
        conversation_id: &str,
        req: &PostBusToolCall,
        timeout_ms: Option<u64>,
    ) -> Result<BusToolResultLookup, Error> {
        let outcome = self.post_bus_tool_call(conversation_id, req).await?;
        let receipt = match outcome {
            PostBusToolCallOutcome::Produced(r) => r,
            // A parked approval means no Kafka record exists yet.
            // The natural request/response wait would never resolve.
            // Surface a typed error so callers don't time out
            // mysteriously.
            PostBusToolCallOutcome::Parked(p) => {
                return Err(Error::Configuration(format!(
                    "tool-call parked for approval (id {}); cannot wait for result \
                     until an operator calls approve",
                    p.approval_id,
                )));
            }
        };
        // Phase 10: read-side identity is grant-derived now, no
        // longer a query parameter. The agent_id bound to the
        // caller's API-key grant is what the server uses for the
        // participant-ACL check.
        let _ = req; // suppress unused warning when caller didn't set sender
        self.lookup_bus_tool_result(
            &receipt.call_id,
            &BusToolResultLookupParams {
                conversation_id: receipt.conversation_id,
                cursor: Some(receipt.cursor),
                timeout_ms,
            },
        )
        .await
    }

    // ----- Phase 6b: streaming envelopes -----

    /// Append a stream-chunk envelope to a conversation. The bus
    /// stamps `acteon.envelope.kind = stream_chunk`, `acteon.stream.id`,
    /// and `acteon.stream.seq` headers so subscribers can header-filter
    /// without parsing the chunk body.
    pub async fn post_bus_stream_chunk(
        &self,
        conversation_id: &str,
        req: &PostBusStreamChunk,
    ) -> Result<BusStreamEnvelopeReceipt, Error> {
        let url = self.conversation_url(conversation_id, Some("stream-chunks"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusStreamEnvelopeReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Append the terminal `stream_end` marker. Once produced, SSE
    /// consumers of `GET /v1/bus/streams/.../{stream_id}` close their
    /// connection on observing this record.
    pub async fn post_bus_stream_end(
        &self,
        conversation_id: &str,
        req: &PostBusStreamEnd,
    ) -> Result<BusStreamEnvelopeReceipt, Error> {
        let url = self.conversation_url(conversation_id, Some("stream-end"));
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusStreamEnvelopeReceipt>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    // ----- Phase 6c: pre-publish HITL approvals -----

    /// List parked approvals for a tenant. Filter by status or
    /// conversation via `params`.
    pub async fn list_bus_approvals(
        &self,
        params: &ListBusApprovalsParams,
    ) -> Result<ListBusApprovalsResponse, Error> {
        let url = format!("{}/v1/bus/approvals", self.base_url);
        let resp = self
            .add_auth(self.client.get(&url))
            .query(params)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<ListBusApprovalsResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Fetch a single approval by id.
    pub async fn get_bus_approval(&self, approval_id: &str) -> Result<BusApprovalView, Error> {
        let url = format!(
            "{}/v1/bus/approvals/{}",
            self.base_url,
            encode_segment(approval_id),
        );
        let resp = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusApprovalView>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Approve a parked tool-call. The server produces the original
    /// envelope to Kafka with the same headers it would have stamped
    /// on a non-gated post, plus an `acteon.approval.id` audit
    /// header.
    pub async fn approve_bus_approval(
        &self,
        approval_id: &str,
        req: &BusApprovalDecisionRequest,
    ) -> Result<BusApprovalDecisionResponse, Error> {
        self.post_bus_approval_decision(approval_id, "approve", req)
            .await
    }

    /// Reject a parked tool-call. No Kafka record is produced.
    pub async fn reject_bus_approval(
        &self,
        approval_id: &str,
        req: &BusApprovalDecisionRequest,
    ) -> Result<BusApprovalDecisionResponse, Error> {
        self.post_bus_approval_decision(approval_id, "reject", req)
            .await
    }

    async fn post_bus_approval_decision(
        &self,
        approval_id: &str,
        verb: &str,
        req: &BusApprovalDecisionRequest,
    ) -> Result<BusApprovalDecisionResponse, Error> {
        let url = format!(
            "{}/v1/bus/approvals/{}/{verb}",
            self.base_url,
            encode_segment(approval_id),
        );
        let resp = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        if resp.status().is_success() {
            resp.json::<BusApprovalDecisionResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(map_error(resp).await)
        }
    }

    /// Build the SSE consume URL for a stream. Useful when the caller
    /// wants to plug it into a browser `EventSource`, `curl
    /// -N --header 'accept: text/event-stream'`, or any other
    /// SSE-aware client. Encodes path segments per the bus URL rules.
    #[must_use]
    pub fn bus_stream_consume_url(&self, conversation_id: &str, stream_id: &str) -> String {
        format!(
            "{}/v1/bus/streams/{}/{}",
            self.base_url,
            encode_segment(conversation_id),
            encode_segment(stream_id),
        )
    }
}
