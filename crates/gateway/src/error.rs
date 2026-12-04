use thiserror::Error;

/// Errors that can occur during gateway dispatch operations.
#[derive(Debug, Error)]
pub enum GatewayError {
    /// An error occurred in the state store.
    #[error("state error: {0}")]
    State(#[from] acteon_state::StateError),

    /// An error occurred during rule evaluation.
    #[error("rule error: {0}")]
    Rule(#[from] acteon_rules::RuleError),

    /// An error from a provider operation.
    #[error("provider error: {0}")]
    Provider(#[from] acteon_provider::ProviderError),

    /// The requested provider was not found in the registry.
    #[error("provider not found: {0}")]
    ProviderNotFound(String),

    /// Failed to acquire a distributed lock.
    #[error("lock acquisition failed: {0}")]
    LockFailed(String),

    /// The gateway was misconfigured (e.g. missing required components).
    #[error("configuration error: {0}")]
    Configuration(String),

    /// The approval token was not found or has expired.
    #[error("approval not found")]
    ApprovalNotFound,

    /// The approval has already been approved or rejected.
    #[error("approval already decided: {0}")]
    ApprovalAlreadyDecided(String),

    /// An error occurred during chain execution.
    #[error("chain error: {0}")]
    ChainError(String),

    /// An error occurred in the worker task queue (unknown task, lease
    /// token mismatch, invalid state transition).
    #[error("task queue error: {0}")]
    TaskQueue(String),

    /// A pre-dispatch enrichment step failed with `FailClosed` policy.
    #[error("enrichment failed: {0}")]
    Enrichment(String),

    /// Template rendering failed.
    #[error("template render error: {0}")]
    TemplateRender(String),

    /// An attachment could not be resolved.
    #[error("attachment error: {0}")]
    Attachment(String),

    /// The pre-execution **intent** audit record could not be durably
    /// persisted in compliance mode (`sync_audit_writes`). The gateway fails
    /// **closed before executing the provider**, so the action did NOT run —
    /// no side effect occurred and there is nothing unaudited to reconcile.
    /// This is the genuine compliance guarantee: an action that cannot be
    /// recorded is never executed.
    #[error("intent audit write failed; action not executed (compliance fail-closed): {0}")]
    AuditWriteFailed(String),
}

impl From<acteon_state::schedules::ScheduleError> for GatewayError {
    fn from(error: acteon_state::schedules::ScheduleError) -> Self {
        match error {
            acteon_state::schedules::ScheduleError::Store(error) => Self::State(error),
            other => Self::Configuration(other.to_string()),
        }
    }
}

impl GatewayError {
    /// Returns a redacted, safe error message suitable for return to API
    /// consumers while preventing information leakage (internal IPs, stack
    /// traces, or truncated bodies from upstream services).
    pub fn public_message(&self) -> String {
        match self {
            Self::Provider(e) => format!("provider error: {}", e.public_message()),
            Self::ProviderNotFound(name) => format!("provider '{name}' not found"),
            Self::TemplateRender(_) => {
                "template rendering failed due to internal error".to_string()
            }
            Self::ApprovalNotFound => "approval not found".to_string(),
            Self::ApprovalAlreadyDecided(_) => "approval already decided".to_string(),
            // Task-queue errors are caller-actionable (unknown task, stale
            // lease) and contain no internal details.
            Self::TaskQueue(msg) => format!("task queue error: {msg}"),
            // All other variants may contain internal details (state store errors,
            // lock contention info, rule engine internals). Redact them.
            _ => "internal gateway error".to_string(),
        }
    }
}
