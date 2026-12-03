//! Capability-scoped application operations for the agentic bus.
//!
//! HTTP handlers remain in `api::bus`; durable topic/schema,
//! agent/conversation, and approval transitions live behind these domain
//! boundaries so recovery code does not depend on request state.

pub(crate) mod agent_conversation;
pub(crate) mod topic_schema;
