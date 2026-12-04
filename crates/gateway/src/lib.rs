pub mod admission;
pub mod agent_runtime;
pub(crate) mod audit_helpers;
pub mod background;
pub mod builder;
pub mod chain;
mod chain_domain;
pub mod circuit_breaker;
pub mod encrypting_dlq;
pub mod enrichment;
pub mod error;
pub mod execution;
pub mod gateway;
pub mod group_manager;
pub mod metrics;
mod planned_chain;
mod quota_enforcement;
pub mod recurring_overlap;
mod retention_authority;
mod rule_configuration;
mod scheduled;
mod silence_enforcement;
pub(crate) mod sync_state;
pub mod task_authorization;
pub mod task_chain_bridge;
pub mod task_engine;
pub mod task_queue;
pub mod template_engine;
mod template_management;
mod time_interval_management;
pub mod watcher;
pub mod workflow;
pub mod workflow_context;

pub use acteon_executor::{DeadLetterEntry, DeadLetterQueue, DeadLetterSink};
pub use background::{
    ApprovalRetryEvent, BackgroundConfig, BackgroundJob, BackgroundProcessor,
    BackgroundProcessorBuilder, ChainAdvanceEvent, GroupFlushEvent, TimeoutEvent,
};
pub use builder::GatewayBuilder;
pub use circuit_breaker::{CircuitBreakerConfig, CircuitBreakerRegistry, CircuitState};
pub use encrypting_dlq::EncryptingDeadLetterSink;
pub use error::GatewayError;
pub use execution::ExecutionFilter;
pub use gateway::{
    ApprovalKey, ApprovalKeySet, ApprovalRecord, ApprovalStatus, Gateway, GatewayListPage,
};
pub use group_manager::GroupManager;
pub use metrics::{GatewayMetrics, MetricsSnapshot, ProviderMetrics, ProviderStatsSnapshot};
pub use recurring_overlap::OverlapDecision;
pub use silence_enforcement::CachedSilence;
pub use task_authorization::{
    TaskAuthorizationVerification, TaskAuthorizationVerificationError, TaskAuthorizationVerifier,
    VerifiedTaskAuthorization,
};
pub use task_chain_bridge::{
    BridgeError as TaskChainBridgeError, link_task_to_chain, project_chain_status_to_task_state,
    project_chain_to_linked_task,
};
pub use task_engine::{
    MAX_CAS_RETRY_ATTEMPTS as A2A_MAX_CAS_RETRY_ATTEMPTS,
    MESSAGE_DEDUP_TTL as A2A_MESSAGE_DEDUP_TTL, PushDeadLetterResolution, ScopedTaskEngine,
    TaskEngine, TaskEngineError, TaskPushDeliveryClaim, TaskPushReadyHint, TaskScope,
};
pub use time_interval_management::{TimeIntervalDecision, time_interval_cache_id};
pub use watcher::RuleWatcher;
pub use workflow::WorkflowFilter;

pub use admission::{
    DispatchAdmissionConfig, DispatchAdmissionError, DispatchReceipt, DispatchReceiptStatus,
    DispatchResolution, DurableDispatchResult,
};
