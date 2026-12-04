//! Background processor for periodic tasks.
//!
//! The background processor handles:
//! - Flushing event groups when their `notify_at` time is reached
//! - Processing state machine timeouts
//! - Cleaning up expired state entries

mod ticks;
mod workers;

pub use ticks::BackgroundJob;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{broadcast, mpsc};
use tracing::{error, info};

use acteon_audit::store::AuditStore;
use acteon_core::{EventGroup, StateMachineConfig, StreamEvent};
use acteon_state::StateStore;
use acteon_state::repair::RepairScope;
use acteon_state::scan::{ScanBudget, ScanProgress};
use tokio_util::sync::CancellationToken;

use acteon_crypto::PayloadEncryptor;

use crate::group_manager::GroupManager;
use crate::metrics::GatewayMetrics;

/// Configuration for the background processor.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct BackgroundConfig {
    /// Per-traversal recovery admission budget. Already admitted effects finish
    /// under their own protocols; this is not an external-effect timeout.
    pub recovery_budget: ScanBudget,
    /// How often to process durable repair tickets (default: 5 seconds).
    pub repair_interval: Duration,
    /// How often to check for ready groups (default: 5 seconds).
    pub group_flush_interval: Duration,
    /// How often to check for state machine timeouts (default: 10 seconds).
    pub timeout_check_interval: Duration,
    /// How often to run cleanup tasks (default: 60 seconds).
    pub cleanup_interval: Duration,
    /// Whether group flushing is enabled.
    pub enable_group_flush: bool,
    /// Whether timeout processing is enabled.
    pub enable_timeout_processing: bool,
    /// Whether approval notification retry is enabled (default: true).
    pub enable_approval_retry: bool,
    /// Whether chain advancement is enabled (default: true).
    pub enable_chain_advancement: bool,
    /// How often to check for pending chains (default: 5 seconds).
    pub chain_check_interval: Duration,
    /// Whether scheduled action processing is enabled (default: false).
    pub enable_scheduled_actions: bool,
    /// How often to check for due scheduled actions (default: 5 seconds).
    pub scheduled_check_interval: Duration,
    /// Whether recurring action processing is enabled (default: false).
    pub enable_recurring_actions: bool,
    /// How often to check for due recurring actions (default: 60 seconds).
    pub recurring_check_interval: Duration,
    /// Whether the data retention reaper is enabled (default: false).
    pub enable_retention_reaper: bool,
    /// How often to run the data retention reaper (default: 3600 seconds).
    pub retention_check_interval: Duration,
    /// Whether the stale-task reaper is enabled (default: false).
    pub enable_stale_task_reaper: bool,
    /// How often to run the stale-task reaper (default: 60 seconds).
    pub stale_task_check_interval: Duration,
    /// Whether periodic template sync from state store is enabled (default: false).
    pub enable_template_sync: bool,
    /// How often to sync templates from the state store (default: 30 seconds).
    pub template_sync_interval: Duration,
    /// Whether periodic silence sync from state store is enabled (default: true).
    ///
    /// Required for HA deployments: silences created on one gateway
    /// instance must propagate to peer instances within the sync
    /// interval, otherwise an operator silencing an alert via one
    /// instance will see notifications continue to fire from its peers.
    pub enable_silence_sync: bool,
    /// How often to sync silences from the state store (default: 10 seconds).
    pub silence_sync_interval: Duration,
    /// Whether periodic time-interval sync from the state store is enabled
    /// (default: true). Required for HA deployments so a time interval
    /// created on one gateway becomes visible on its peers within the
    /// sync interval.
    pub enable_time_interval_sync: bool,
    /// How often to sync time intervals from the state store (default: 30 seconds).
    pub time_interval_sync_interval: Duration,
    /// Whether periodic event-group sync from state store is enabled
    /// (default: true). Required for HA deployments with persistent
    /// groups: without sync, a group flushed by instance A still
    /// appears pending on instance B's local cache, wasting CAS
    /// attempts and causing log noise. The per-flush CAS claim
    /// already prevents double-fire; sync makes the local state
    /// eventually consistent with reality.
    pub enable_group_sync: bool,
    /// How often to sync groups from the state store (default: 30 seconds).
    pub group_sync_interval: Duration,
    /// Namespace to scan for timeouts (required for timeout processing).
    pub namespace: String,
    /// Tenant to scan for timeouts (required for timeout processing).
    pub tenant: String,
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            recovery_budget: ScanBudget {
                max_records: 64,
                max_pages: 2,
                page_size: 64,
                max_duration: Duration::from_secs(2),
            },
            repair_interval: Duration::from_secs(5),
            group_flush_interval: Duration::from_secs(5),
            timeout_check_interval: Duration::from_secs(10),
            cleanup_interval: Duration::from_secs(60),
            enable_group_flush: true,
            enable_timeout_processing: true,
            enable_approval_retry: true,
            enable_chain_advancement: true,
            chain_check_interval: Duration::from_secs(5),
            enable_scheduled_actions: false,
            scheduled_check_interval: Duration::from_secs(5),
            enable_recurring_actions: false,
            recurring_check_interval: Duration::from_secs(60),
            enable_retention_reaper: false,
            retention_check_interval: Duration::from_secs(3600),
            enable_stale_task_reaper: false,
            stale_task_check_interval: Duration::from_secs(60),
            enable_template_sync: false,
            template_sync_interval: Duration::from_secs(30),
            enable_silence_sync: true,
            silence_sync_interval: Duration::from_secs(10),
            enable_time_interval_sync: true,
            time_interval_sync_interval: Duration::from_secs(30),
            enable_group_sync: true,
            group_sync_interval: Duration::from_secs(30),
            namespace: String::new(),
            tenant: String::new(),
        }
    }
}

impl BackgroundConfig {
    /// Lease duration for a recurring-action claim.
    ///
    /// The lease spans at least two polling windows, plus a fixed recovery
    /// margin. This keeps a delayed peer poll from taking over work that a
    /// healthy dispatcher has already claimed.
    #[must_use]
    pub fn recurring_claim_ttl(&self) -> Duration {
        self.recurring_check_interval
            .checked_mul(2)
            .unwrap_or(Duration::MAX)
            .saturating_add(Duration::from_secs(30))
    }
}

/// Event emitted when a group is flushed.
#[derive(Debug, Clone)]
pub struct GroupFlushEvent {
    /// The flushed group.
    pub group: EventGroup,
    /// When the flush occurred.
    pub flushed_at: chrono::DateTime<Utc>,
}

/// Event emitted when a state machine timeout fires.
#[derive(Debug, Clone)]
pub struct TimeoutEvent {
    /// The fingerprint of the event that timed out.
    pub fingerprint: String,
    /// The state machine name.
    pub state_machine: String,
    /// The previous state before timeout.
    pub previous_state: String,
    /// The new state after timeout transition.
    pub new_state: String,
    /// When the timeout fired.
    pub fired_at: chrono::DateTime<Utc>,
    /// Captured trace context from the event that created the timeout.
    pub trace_context: std::collections::HashMap<String, String>,
}

/// Event emitted when a chain needs advancement.
#[derive(Debug, Clone)]
pub struct ChainAdvanceEvent {
    /// Namespace of the chain.
    pub namespace: String,
    /// Tenant of the chain.
    pub tenant: String,
    /// The chain execution ID.
    pub chain_id: String,
}

/// Event emitted when a scheduled action is due for dispatch.
///
/// Consume through [`crate::Gateway::dispatch_scheduled_action`] to validate
/// ownership, renew the lease, and durably acknowledge the outcome.
#[derive(Debug, Clone)]
pub struct ScheduledActionDueEvent {
    /// Opaque delivery ownership token; consume via `Gateway::dispatch_scheduled_action`.
    pub delivery_token: String,
    /// Namespace of the scheduled action.
    pub namespace: String,
    /// Tenant of the scheduled action.
    pub tenant: String,
    /// The scheduled action ID.
    pub action_id: String,
    /// Action snapshot for observers; the consumer reloads the authoritative record.
    pub action: acteon_core::Action,
}

/// Event emitted when a recurring action is due for dispatch.
///
/// The consumer should construct a concrete [`Action`](acteon_core::Action)
/// from the recurring action template and dispatch it through the gateway.
/// After successful dispatch, the consumer updates `last_executed_at`,
/// increments `execution_count`, and re-indexes the next occurrence.
#[derive(Debug, Clone)]
pub struct RecurringActionDueEvent {
    /// Namespace of the recurring action.
    pub namespace: String,
    /// Tenant of the recurring action.
    pub tenant: String,
    /// The recurring action ID.
    pub recurring_id: String,
    /// The deserialized recurring action definition.
    pub recurring_action: acteon_core::RecurringAction,
}

/// Event emitted when a pending approval needs notification retry.
#[derive(Debug, Clone)]
pub struct ApprovalRetryEvent {
    /// Namespace of the approval.
    pub namespace: String,
    /// Tenant of the approval.
    pub tenant: String,
    /// The approval ID.
    pub approval_id: String,
    /// The full approval record (contains action, URLs, etc.).
    pub record: crate::gateway::ApprovalRecord,
}

/// Owns all process-local progress for coordinated chain recovery. Durable
/// records remain authoritative; restart intentionally begins a new bounded
/// audit, while one running processor cannot let the independent cursors drift
/// into unrelated owners.
#[derive(Default)]
pub(crate) struct ChainRecoveryProgress {
    canonical: ScanProgress,
    legacy_hints: ScanProgress,
    work_scopes: ScanProgress,
    work_by_scope: BTreeMap<RepairScope, ScanProgress>,
    ticket_audit: ScanProgress,
}

/// Background processor for periodic gateway tasks.
pub struct BackgroundProcessor {
    pub(crate) config: BackgroundConfig,
    pub(crate) clock: Arc<dyn acteon_time::Clock>,
    pub(crate) group_manager: Arc<GroupManager>,
    #[allow(dead_code)] // Will be used for timeout processing
    pub(crate) state: Arc<dyn StateStore>,
    #[allow(dead_code)] // Used for timeout configuration reference
    pub(crate) state_machines: Vec<StateMachineConfig>,
    shutdown_rx: mpsc::Receiver<()>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) chain_recovery: ChainRecoveryProgress,
    pub(crate) approval_retry_scan: ScanProgress,
    pub(crate) stale_task_scan: ScanProgress,
    pub(crate) task_audit_scan: ScanProgress,
    pub(crate) scheduled_repair_scan: ScanProgress,
    pub(crate) scheduled_due_scan: ScanProgress,
    pub(crate) scheduled_due_horizon: Option<i64>,
    pub(crate) timeout_due_scan: ScanProgress,
    pub(crate) timeout_due_horizon: Option<i64>,
    pub(crate) chain_ready_scan: ScanProgress,
    pub(crate) chain_ready_horizon: Option<i64>,
    pub(crate) recurring_due_scan: ScanProgress,
    pub(crate) recurring_due_horizon: Option<i64>,
    pub(crate) worker_repair_scan: ScanProgress,
    pub(crate) worker_pending_scan: ScanProgress,
    pub(crate) worker_leased_scan: ScanProgress,
    pub(crate) workflow_repair_scan: ScanProgress,
    pub(crate) history_cleanup: crate::execution::retention::HistoryCleanupProgress,
    pub(crate) pinned_definition_gc: crate::execution::PinnedDefinitionGcProgress,
    /// Channel to send group flush events.
    pub(crate) group_flush_tx: Option<mpsc::Sender<GroupFlushEvent>>,
    /// Channel to send timeout events.
    pub(crate) timeout_tx: Option<mpsc::Sender<TimeoutEvent>>,
    /// Channel to send approval retry events.
    pub(crate) approval_retry_tx: Option<mpsc::Sender<ApprovalRetryEvent>>,
    /// Channel to send chain advance events.
    pub(crate) chain_advance_tx: Option<mpsc::Sender<ChainAdvanceEvent>>,
    /// Channel to send scheduled action due events.
    pub(crate) scheduled_action_tx: Option<mpsc::Sender<ScheduledActionDueEvent>>,
    /// Channel to send recurring action due events.
    pub(crate) recurring_action_tx: Option<mpsc::Sender<RecurringActionDueEvent>>,
    /// Optional payload encryptor for decrypting state values.
    pub(crate) payload_encryptor: Option<Arc<PayloadEncryptor>>,
    /// Gateway metrics for tracking background tasks.
    pub(crate) metrics: Arc<GatewayMetrics>,
    /// Recurring-index reconciliation is spread across scheduling turns. The
    /// durable counter serves the gauge while a bounded traversal is in
    /// progress; only a completed traversal replaces its value.
    pub(crate) recurring_tick_count: u64,
    pub(crate) recurring_reconcile_scan: ScanProgress,
    pub(crate) recurring_reconcile_count: usize,
    pub(crate) recurring_reconcile_active: bool,
    pub(crate) group_sync_scan: ScanProgress,
    pub(crate) group_sync_snapshot: HashMap<String, EventGroup>,
    pub(crate) template_sync: workers::config_sync::TemplateSyncProgress,
    pub(crate) quota_repair: acteon_state::quotas::QuotaRepairProgress,
    pub(crate) silence_sync: workers::config_sync::CacheSyncProgress,
    pub(crate) time_interval_sync: workers::config_sync::CacheSyncProgress,
    /// In-memory copy of retention policies for the reaper.
    pub(crate) retention_policies: HashMap<String, acteon_core::RetentionPolicy>,
    pub(crate) retention_progress: workers::retention::RetentionProgress,
    /// Optional gateway reference for template sync.
    pub(crate) gateway: Option<Arc<crate::gateway::Gateway>>,
    /// Optional audit sink. When set, the stale-task reaper records an
    /// A2A task-transition audit entry for every task it reaps.
    pub(crate) audit: Option<Arc<dyn AuditStore>>,
    /// SSE broadcast channel for real-time `StreamEvent`s. When set,
    /// the processor emits `GroupResolved` after a flush and
    /// `ActionStatusChanged` after a timeout-driven transition so
    /// subscribers see the same lifecycle events the inline gateway
    /// emits.
    pub(crate) stream_tx: Option<broadcast::Sender<StreamEvent>>,
}

impl BackgroundProcessor {
    /// Create a new background processor.
    pub fn new(
        config: BackgroundConfig,
        group_manager: Arc<GroupManager>,
        state: Arc<dyn StateStore>,
        metrics: Arc<GatewayMetrics>,
        state_machines: Vec<StateMachineConfig>,
        shutdown_rx: mpsc::Receiver<()>,
    ) -> Self {
        Self {
            config,
            clock: Arc::new(acteon_time::SystemClock::default()),
            group_manager,
            state,
            metrics,
            recurring_tick_count: 0,
            recurring_reconcile_scan: ScanProgress::default(),
            recurring_reconcile_count: 0,
            recurring_reconcile_active: false,
            group_sync_scan: ScanProgress::default(),
            group_sync_snapshot: HashMap::new(),
            template_sync: workers::config_sync::TemplateSyncProgress::default(),
            quota_repair: acteon_state::quotas::QuotaRepairProgress::default(),
            silence_sync: workers::config_sync::CacheSyncProgress::default(),
            time_interval_sync: workers::config_sync::CacheSyncProgress::default(),
            state_machines,
            shutdown_rx,
            shutdown: CancellationToken::new(),
            chain_recovery: ChainRecoveryProgress::default(),
            approval_retry_scan: ScanProgress::default(),
            stale_task_scan: ScanProgress::default(),
            task_audit_scan: ScanProgress::default(),
            scheduled_repair_scan: ScanProgress::default(),
            scheduled_due_scan: ScanProgress::default(),
            scheduled_due_horizon: None,
            timeout_due_scan: ScanProgress::default(),
            timeout_due_horizon: None,
            chain_ready_scan: ScanProgress::default(),
            chain_ready_horizon: None,
            recurring_due_scan: ScanProgress::default(),
            recurring_due_horizon: None,
            worker_repair_scan: ScanProgress::default(),
            worker_pending_scan: ScanProgress::default(),
            worker_leased_scan: ScanProgress::default(),
            workflow_repair_scan: ScanProgress::default(),
            history_cleanup: crate::execution::retention::HistoryCleanupProgress::default(),
            pinned_definition_gc: crate::execution::PinnedDefinitionGcProgress::default(),
            group_flush_tx: None,
            timeout_tx: None,
            approval_retry_tx: None,
            chain_advance_tx: None,
            scheduled_action_tx: None,
            recurring_action_tx: None,
            payload_encryptor: None,
            retention_policies: HashMap::new(),
            retention_progress: workers::retention::RetentionProgress::default(),
            gateway: None,
            audit: None,
            stream_tx: None,
        }
    }

    /// Use the same clock as the gateway, group manager, and state store.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn acteon_time::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Set the SSE broadcast channel so background tasks can emit
    /// real-time events to /v1/subscribe consumers.
    #[must_use]
    pub fn with_stream_tx(mut self, tx: broadcast::Sender<StreamEvent>) -> Self {
        self.stream_tx = Some(tx);
        self
    }

    /// Best-effort emission helper. Send failure means no live
    /// subscribers, not a processor error.
    pub(crate) fn emit_stream_event(&self, event: StreamEvent) {
        if let Some(ref tx) = self.stream_tx {
            let _ = tx.send(event);
        }
    }

    /// Set the audit sink so the stale-task reaper records an audit
    /// entry for every task it transitions to `Failed`.
    #[must_use]
    pub fn with_audit_store(mut self, audit: Arc<dyn AuditStore>) -> Self {
        self.audit = Some(audit);
        self
    }

    /// Set the retention policies for the reaper.
    #[must_use]
    pub fn with_retention_policies(
        mut self,
        policies: HashMap<String, acteon_core::RetentionPolicy>,
    ) -> Self {
        self.retention_policies = policies;
        self
    }

    /// Set the gateway reference for periodic template sync.
    #[must_use]
    pub fn with_gateway(mut self, gateway: Arc<crate::gateway::Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// Set the payload encryptor for decrypting state values.
    #[must_use]
    pub fn with_payload_encryptor(mut self, enc: Arc<PayloadEncryptor>) -> Self {
        self.payload_encryptor = Some(enc);
        self
    }

    /// Decrypt a state value if a payload encryptor is configured, otherwise passthrough.
    fn decrypt_state_value(
        &self,
        value: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        match self.payload_encryptor {
            Some(ref enc) => Ok(enc.decrypt_str(value)?),
            None => Ok(value.to_owned()),
        }
    }

    /// Set a channel to receive group flush events.
    #[must_use]
    pub fn with_group_flush_channel(mut self, tx: mpsc::Sender<GroupFlushEvent>) -> Self {
        self.group_flush_tx = Some(tx);
        self
    }

    /// Set a channel to receive timeout events.
    #[must_use]
    pub fn with_timeout_channel(mut self, tx: mpsc::Sender<TimeoutEvent>) -> Self {
        self.timeout_tx = Some(tx);
        self
    }

    /// Set a channel to receive approval retry events.
    #[must_use]
    pub fn with_approval_retry_channel(mut self, tx: mpsc::Sender<ApprovalRetryEvent>) -> Self {
        self.approval_retry_tx = Some(tx);
        self
    }

    /// Set a channel to receive chain advance events.
    #[must_use]
    pub fn with_chain_advance_channel(mut self, tx: mpsc::Sender<ChainAdvanceEvent>) -> Self {
        self.chain_advance_tx = Some(tx);
        self
    }

    /// Set a channel to receive scheduled action due events.
    #[must_use]
    pub fn with_scheduled_action_channel(
        mut self,
        tx: mpsc::Sender<ScheduledActionDueEvent>,
    ) -> Self {
        self.scheduled_action_tx = Some(tx);
        self
    }

    /// Set a channel to receive recurring action due events.
    #[must_use]
    pub fn with_recurring_action_channel(
        mut self,
        tx: mpsc::Sender<RecurringActionDueEvent>,
    ) -> Self {
        self.recurring_action_tx = Some(tx);
        self
    }

    /// Run enabled workers until shutdown, using the injected clock.
    ///
    /// Each worker runs immediately once. Subsequent ticks wait one full
    /// period after that worker completes, skipping missed polls instead of
    /// replaying a burst. Simultaneous deadlines follow [`BackgroundJob::ALL`]
    /// order. Shutdown wins over a ready timer. Cooperative discovery stops;
    /// already admitted repairs finish under their existing effect protocols.
    /// Invalid zero periods are logged and stop the processor.
    pub async fn run(&mut self) {
        if let Err(error) = self.validate_periods() {
            error!(error, "invalid background schedule");
            return;
        }
        info!("background processor starting");
        // Split the receiver from the tick borrow so shutdown can notify a
        // cooperative tick without dropping an admitted external effect.
        let mut receiver = std::mem::replace(&mut self.shutdown_rx, mpsc::channel(1).1);
        let shutdown = self.shutdown.clone();
        let now = self.clock.monotonic();
        let mut schedule: Vec<_> = BackgroundJob::ALL
            .into_iter()
            .filter_map(|job| {
                job.period(&self.config)
                    .map(|period| (job, period, Some(now)))
            })
            .collect();
        loop {
            let next = schedule
                .iter()
                .enumerate()
                .filter_map(|(index, (_, _, deadline))| deadline.map(|at| (index, at)))
                .min_by_key(|&(index, at)| (at, index));
            let Some((index, deadline)) = next else {
                receiver.recv().await;
                break;
            };
            tokio::select! {
                biased;
                _ = receiver.recv() => break,
                () = self.clock.sleep_until(deadline) => {}
            }
            let (job, period, _) = schedule[index];
            let result = {
                let tick = Box::pin(self.tick(job));
                tokio::pin!(tick);
                tokio::select! {
                    biased;
                    _ = receiver.recv() => {
                        shutdown.cancel();
                        tick.await
                    },
                    result = &mut tick => result,
                }
            };
            if let Err(error) = result {
                error!(?job, %error, "background tick failed");
            }
            if shutdown.is_cancelled() {
                break;
            }
            schedule[index].2 = self.clock.monotonic().checked_add(period);
        }
        info!("background processor stopped");
    }

    fn validate_periods(&self) -> Result<(), &'static str> {
        validate_periods(&self.config)
    }
}

fn validate_periods(config: &BackgroundConfig) -> Result<(), &'static str> {
    config
        .recovery_budget
        .validate()
        .map_err(|_| "invalid recovery scan budget")?;
    if BackgroundJob::ALL
        .into_iter()
        .any(|job| job.period(config).is_some_and(|p| p.is_zero()))
    {
        return Err("enabled background worker intervals must be nonzero");
    }
    Ok(())
}

/// Builder for creating a background processor.
pub struct BackgroundProcessorBuilder {
    clock: Arc<dyn acteon_time::Clock>,
    config: BackgroundConfig,
    group_manager: Option<Arc<GroupManager>>,
    state: Option<Arc<dyn StateStore>>,
    state_machines: Vec<StateMachineConfig>,
    group_flush_tx: Option<mpsc::Sender<GroupFlushEvent>>,
    timeout_tx: Option<mpsc::Sender<TimeoutEvent>>,
    approval_retry_tx: Option<mpsc::Sender<ApprovalRetryEvent>>,
    chain_advance_tx: Option<mpsc::Sender<ChainAdvanceEvent>>,
    scheduled_action_tx: Option<mpsc::Sender<ScheduledActionDueEvent>>,
    recurring_action_tx: Option<mpsc::Sender<RecurringActionDueEvent>>,
    payload_encryptor: Option<Arc<PayloadEncryptor>>,
    metrics: Option<Arc<GatewayMetrics>>,
    gateway: Option<Arc<crate::gateway::Gateway>>,
    audit: Option<Arc<dyn AuditStore>>,
    stream_tx: Option<broadcast::Sender<StreamEvent>>,
}

impl BackgroundProcessorBuilder {
    /// Create a new builder with default configuration.
    #[must_use]
    pub fn new() -> Self {
        Self {
            clock: Arc::new(acteon_time::SystemClock::default()),
            config: BackgroundConfig::default(),
            group_manager: None,
            state: None,
            state_machines: Vec::new(),
            group_flush_tx: None,
            timeout_tx: None,
            approval_retry_tx: None,
            chain_advance_tx: None,
            scheduled_action_tx: None,
            recurring_action_tx: None,
            payload_encryptor: None,
            metrics: None,
            gateway: None,
            audit: None,
            stream_tx: None,
        }
    }

    /// Use the same clock as all components sharing this processor's state.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn acteon_time::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Set the SSE broadcast sender so background workers can emit
    /// real-time events (e.g. `GroupResolved`, `ActionStatusChanged`).
    #[must_use]
    pub fn stream_tx(mut self, tx: broadcast::Sender<StreamEvent>) -> Self {
        self.stream_tx = Some(tx);
        self
    }

    /// Set the audit store. When set, the stale-task reaper records an
    /// A2A task-transition audit entry for every task it reaps. Pass
    /// the gateway's compliance-decorated store so reaped-task records
    /// share the hash chain with action records.
    #[must_use]
    pub fn audit(mut self, audit: Arc<dyn AuditStore>) -> Self {
        self.audit = Some(audit);
        self
    }

    /// Set the metrics for the background processor.
    #[must_use]
    pub fn metrics(mut self, metrics: Arc<GatewayMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Set the payload encryptor for decrypting state values.
    #[must_use]
    pub fn payload_encryptor(mut self, enc: Arc<PayloadEncryptor>) -> Self {
        self.payload_encryptor = Some(enc);
        self
    }

    /// Set the configuration.
    #[must_use]
    pub fn config(mut self, config: BackgroundConfig) -> Self {
        self.config = config;
        self
    }

    /// Set the group manager.
    #[must_use]
    pub fn group_manager(mut self, manager: Arc<GroupManager>) -> Self {
        self.group_manager = Some(manager);
        self
    }

    /// Set the state store.
    #[must_use]
    pub fn state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.state = Some(state);
        self
    }

    /// Add state machine configurations.
    #[must_use]
    pub fn state_machines(mut self, machines: Vec<StateMachineConfig>) -> Self {
        self.state_machines = machines;
        self
    }

    /// Set the group flush event channel.
    #[must_use]
    pub fn group_flush_channel(mut self, tx: mpsc::Sender<GroupFlushEvent>) -> Self {
        self.group_flush_tx = Some(tx);
        self
    }

    /// Set the timeout event channel.
    #[must_use]
    pub fn timeout_channel(mut self, tx: mpsc::Sender<TimeoutEvent>) -> Self {
        self.timeout_tx = Some(tx);
        self
    }

    /// Set the approval retry event channel.
    #[must_use]
    pub fn approval_retry_channel(mut self, tx: mpsc::Sender<ApprovalRetryEvent>) -> Self {
        self.approval_retry_tx = Some(tx);
        self
    }

    /// Set the chain advance event channel.
    #[must_use]
    pub fn chain_advance_channel(mut self, tx: mpsc::Sender<ChainAdvanceEvent>) -> Self {
        self.chain_advance_tx = Some(tx);
        self
    }

    /// Set the scheduled action event channel.
    #[must_use]
    pub fn scheduled_action_channel(mut self, tx: mpsc::Sender<ScheduledActionDueEvent>) -> Self {
        self.scheduled_action_tx = Some(tx);
        self
    }

    /// Set the recurring action event channel.
    #[must_use]
    pub fn recurring_action_channel(mut self, tx: mpsc::Sender<RecurringActionDueEvent>) -> Self {
        self.recurring_action_tx = Some(tx);
        self
    }

    /// Set the gateway reference for periodic template sync.
    #[must_use]
    pub fn gateway(mut self, gateway: Arc<crate::gateway::Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// Build the background processor.
    ///
    /// Returns the processor and a shutdown sender.
    pub fn build(self) -> Result<(BackgroundProcessor, mpsc::Sender<()>), &'static str> {
        validate_periods(&self.config)?;
        let group_manager = self.group_manager.ok_or("group_manager is required")?;
        let state = self.state.ok_or("state store is required")?;
        let metrics = self.metrics.ok_or("metrics is required")?;

        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

        let mut processor = BackgroundProcessor::new(
            self.config,
            group_manager,
            state,
            metrics,
            self.state_machines,
            shutdown_rx,
        )
        .with_clock(self.clock);

        if let Some(tx) = self.group_flush_tx {
            processor = processor.with_group_flush_channel(tx);
        }

        if let Some(tx) = self.timeout_tx {
            processor = processor.with_timeout_channel(tx);
        }

        if let Some(tx) = self.approval_retry_tx {
            processor = processor.with_approval_retry_channel(tx);
        }

        if let Some(tx) = self.chain_advance_tx {
            processor = processor.with_chain_advance_channel(tx);
        }

        if let Some(tx) = self.scheduled_action_tx {
            processor = processor.with_scheduled_action_channel(tx);
        }

        if let Some(tx) = self.recurring_action_tx {
            processor = processor.with_recurring_action_channel(tx);
        }

        if let Some(enc) = self.payload_encryptor {
            processor = processor.with_payload_encryptor(enc);
        }

        if let Some(gw) = self.gateway {
            processor = processor.with_gateway(gw);
        }

        if let Some(audit) = self.audit {
            processor = processor.with_audit_store(audit);
        }

        if let Some(tx) = self.stream_tx {
            processor = processor.with_stream_tx(tx);
        }

        Ok((processor, shutdown_tx))
    }
}

impl Default for BackgroundProcessorBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_state::{KeyKind, StateKey};
    use std::sync::Arc;

    use acteon_state_memory::MemoryStateStore;

    #[tokio::test]
    async fn background_processor_starts_and_stops() {
        let group_manager = Arc::new(GroupManager::new());
        let state = Arc::new(MemoryStateStore::new());

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                recovery_budget: BackgroundConfig::default().recovery_budget,
                repair_interval: BackgroundConfig::default().repair_interval,
                group_flush_interval: Duration::from_millis(100),
                timeout_check_interval: Duration::from_millis(100),
                cleanup_interval: Duration::from_millis(100),
                enable_group_flush: true,
                enable_timeout_processing: true,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                chain_check_interval: Duration::from_secs(5),
                enable_scheduled_actions: false,
                scheduled_check_interval: Duration::from_secs(5),
                enable_recurring_actions: false,
                recurring_check_interval: Duration::from_secs(60),
                enable_retention_reaper: false,
                retention_check_interval: Duration::from_secs(3600),
                enable_stale_task_reaper: false,
                stale_task_check_interval: Duration::from_secs(60),
                enable_template_sync: false,
                template_sync_interval: Duration::from_secs(30),
                enable_silence_sync: false,
                silence_sync_interval: Duration::from_secs(10),
                enable_time_interval_sync: false,
                time_interval_sync_interval: Duration::from_secs(30),
                enable_group_sync: false,
                group_sync_interval: Duration::from_secs(30),
                namespace: "test".to_string(),
                tenant: "test-tenant".to_string(),
            })
            .group_manager(group_manager)
            .state(state)
            .build()
            .unwrap();

        // Start processor in background
        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Let it run briefly
        tokio::time::sleep(Duration::from_millis(250)).await;

        // Signal shutdown
        let _ = shutdown_tx.send(()).await;

        // Wait for processor to stop
        let result = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(result.is_ok(), "processor should stop within timeout");
    }

    #[tokio::test]
    async fn background_processor_scheduled_action_config_defaults() {
        let config = BackgroundConfig::default();
        assert!(!config.enable_scheduled_actions);
        assert_eq!(config.scheduled_check_interval, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn background_processor_builder_with_scheduled_channel() {
        let group_manager = Arc::new(GroupManager::new());
        let state = Arc::new(MemoryStateStore::new());
        let (sched_tx, _sched_rx) = mpsc::channel(10);

        let result = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_scheduled_actions: true,
                scheduled_check_interval: Duration::from_millis(100),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(state)
            .scheduled_action_channel(sched_tx)
            .build();

        assert!(
            result.is_ok(),
            "builder with scheduled channel should succeed"
        );
    }

    #[tokio::test]
    async fn background_processor_dispatches_due_scheduled_action() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Manually store a scheduled action that is already due.
        let action_id = "sched-due-001";
        let action = acteon_core::Action::new(
            namespace,
            tenant,
            "email",
            "send_email",
            serde_json::json!({"to": "user@test.com"}),
        );
        let now = Utc::now();
        let past_due = now - chrono::Duration::seconds(10);

        // Store the scheduled action data.
        let sched_key = StateKey::new(namespace, tenant, KeyKind::ScheduledAction, action_id);
        let sched_data = serde_json::json!({
            "action_id": action_id,
            "action": action,
            "scheduled_for": past_due.to_rfc3339(),
            "created_at": (past_due - chrono::Duration::seconds(60)).to_rfc3339(),
        });
        state
            .set(&sched_key, &sched_data.to_string(), None)
            .await
            .unwrap();

        // Store in the pending index with a past-due timestamp.
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingScheduled, action_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        // Build processor with scheduled action channel.
        let (sched_tx, mut sched_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                recovery_budget: BackgroundConfig::default().recovery_budget,
                repair_interval: BackgroundConfig::default().repair_interval,
                group_flush_interval: Duration::from_secs(100),
                timeout_check_interval: Duration::from_secs(100),
                cleanup_interval: Duration::from_secs(100),
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                chain_check_interval: Duration::from_secs(100),
                enable_scheduled_actions: true,
                scheduled_check_interval: Duration::from_millis(50),
                enable_recurring_actions: false,
                recurring_check_interval: Duration::from_secs(60),
                enable_retention_reaper: false,
                retention_check_interval: Duration::from_secs(3600),
                enable_stale_task_reaper: false,
                stale_task_check_interval: Duration::from_secs(60),
                enable_template_sync: false,
                template_sync_interval: Duration::from_secs(30),
                enable_silence_sync: false,
                silence_sync_interval: Duration::from_secs(10),
                enable_time_interval_sync: false,
                time_interval_sync_interval: Duration::from_secs(30),
                enable_group_sync: false,
                group_sync_interval: Duration::from_secs(30),
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .scheduled_action_channel(sched_tx)
            .build()
            .unwrap();

        // Start processor.
        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Wait for the scheduled action event.
        let event = tokio::time::timeout(Duration::from_secs(2), sched_rx.recv())
            .await
            .expect("should receive scheduled action event within timeout");
        assert!(event.is_some(), "event should not be None");

        let event = event.unwrap();
        assert_eq!(event.action_id, action_id);
        assert_eq!(event.namespace, namespace);
        assert_eq!(event.tenant, tenant);
        assert_eq!(event.action.action_type, "send_email");

        // Handoff alone cannot remove either the data or its discovery entry.
        // The consumer must first persist an acknowledged outcome.
        let data = state.get(&sched_key).await.unwrap();
        assert!(
            data.is_some(),
            "scheduled action data should be retained for consumer cleanup (at-least-once)"
        );
        // Pending index survives the unacknowledged handoff.
        let pending_data = state.get(&pending_key).await.unwrap();
        assert!(
            pending_data.is_some(),
            "pending index must remain until acknowledgement"
        );

        // Shutdown.
        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn background_processor_skips_not_yet_due_action() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Store a scheduled action that is NOT yet due (1 hour in the future).
        let action_id = "sched-future-001";
        let action = acteon_core::Action::new(
            namespace,
            tenant,
            "email",
            "send_email",
            serde_json::json!({"to": "user@test.com"}),
        );
        let future_time = Utc::now() + chrono::Duration::hours(1);

        let sched_key = StateKey::new(namespace, tenant, KeyKind::ScheduledAction, action_id);
        let sched_data = serde_json::json!({
            "action_id": action_id,
            "action": action,
            "scheduled_for": future_time.to_rfc3339(),
            "created_at": Utc::now().to_rfc3339(),
        });
        state
            .set(&sched_key, &sched_data.to_string(), None)
            .await
            .unwrap();

        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingScheduled, action_id);
        state
            .set(
                &pending_key,
                &future_time.timestamp_millis().to_string(),
                None,
            )
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, future_time.timestamp_millis())
            .await
            .unwrap();

        let (sched_tx, mut sched_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                recovery_budget: BackgroundConfig::default().recovery_budget,
                repair_interval: BackgroundConfig::default().repair_interval,
                group_flush_interval: Duration::from_secs(100),
                timeout_check_interval: Duration::from_secs(100),
                cleanup_interval: Duration::from_secs(100),
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                chain_check_interval: Duration::from_secs(100),
                enable_scheduled_actions: true,
                scheduled_check_interval: Duration::from_millis(50),
                enable_recurring_actions: false,
                recurring_check_interval: Duration::from_secs(60),
                enable_retention_reaper: false,
                retention_check_interval: Duration::from_secs(3600),
                enable_stale_task_reaper: false,
                stale_task_check_interval: Duration::from_secs(60),
                enable_template_sync: false,
                template_sync_interval: Duration::from_secs(30),
                enable_silence_sync: false,
                silence_sync_interval: Duration::from_secs(10),
                enable_time_interval_sync: false,
                time_interval_sync_interval: Duration::from_secs(30),
                enable_group_sync: false,
                group_sync_interval: Duration::from_secs(30),
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .scheduled_action_channel(sched_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Wait a bit and verify no event was received (action is not yet due).
        let result = tokio::time::timeout(Duration::from_millis(300), sched_rx.recv()).await;
        assert!(
            result.is_err(),
            "should NOT receive event for future-scheduled action"
        );

        // Data should still exist in state store.
        let data = state.get(&sched_key).await.unwrap();
        assert!(data.is_some(), "future-scheduled action data should remain");

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn background_processor_no_channel_skips_scheduled() {
        let group_manager = Arc::new(GroupManager::new());
        let state = Arc::new(MemoryStateStore::new());

        // Enable scheduled actions but do NOT set a channel.
        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                chain_check_interval: Duration::from_secs(100),
                enable_scheduled_actions: true,
                scheduled_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(state)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Should not panic or error even without a channel.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let _ = shutdown_tx.send(()).await;
        let result = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(result.is_ok(), "processor should stop cleanly");
    }

    #[tokio::test]
    async fn background_processor_flushes_ready_groups() {
        let group_manager = Arc::new(GroupManager::new());
        let state = Arc::new(MemoryStateStore::new());

        // Add a group that's already ready (notify_at in the past)
        let past = Utc::now() - chrono::Duration::seconds(10);
        let mut group = EventGroup::new("group-1", "key-1", past);
        group.add_event(acteon_core::GroupedEvent::new(
            acteon_core::types::ActionId::new("action-1".to_string()),
            serde_json::json!({"test": true}),
        ));
        group_manager
            .groups
            .write()
            .insert("key-1".to_string(), group);

        // Create channel to receive flush events
        let (flush_tx, mut flush_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                recovery_budget: BackgroundConfig::default().recovery_budget,
                repair_interval: BackgroundConfig::default().repair_interval,
                group_flush_interval: Duration::from_millis(50),
                timeout_check_interval: Duration::from_secs(100),
                cleanup_interval: Duration::from_secs(100),
                enable_group_flush: true,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                chain_check_interval: Duration::from_secs(5),
                enable_scheduled_actions: false,
                scheduled_check_interval: Duration::from_secs(5),
                enable_recurring_actions: false,
                recurring_check_interval: Duration::from_secs(60),
                enable_retention_reaper: false,
                retention_check_interval: Duration::from_secs(3600),
                enable_stale_task_reaper: false,
                stale_task_check_interval: Duration::from_secs(60),
                enable_template_sync: false,
                template_sync_interval: Duration::from_secs(30),
                enable_silence_sync: false,
                silence_sync_interval: Duration::from_secs(10),
                enable_time_interval_sync: false,
                time_interval_sync_interval: Duration::from_secs(30),
                enable_group_sync: false,
                group_sync_interval: Duration::from_secs(30),
                namespace: "test".to_string(),
                tenant: "test-tenant".to_string(),
            })
            .group_manager(Arc::clone(&group_manager))
            .state(state)
            .group_flush_channel(flush_tx)
            .build()
            .unwrap();

        // Start processor
        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Wait for flush event
        let event = tokio::time::timeout(Duration::from_secs(1), flush_rx.recv()).await;
        assert!(event.is_ok(), "should receive flush event");
        let event = event.unwrap();
        assert!(event.is_some(), "flush event should not be None");

        let flush_event = event.unwrap();
        assert_eq!(flush_event.group.group_id, "group-1");
        assert_eq!(flush_event.group.size(), 1);

        // Shutdown
        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;

        // Group should be removed after flush
        assert_eq!(group_manager.active_group_count(), 0);
    }

    // ---- Recurring action background processor tests ----

    /// Helper to build a test `RecurringAction` with sensible defaults.
    fn make_test_recurring_action(
        id: &str,
        namespace: &str,
        tenant: &str,
        cron_expr: &str,
        enabled: bool,
    ) -> acteon_core::RecurringAction {
        let now = Utc::now();
        acteon_core::RecurringAction {
            id: id.to_string(),
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            cron_expr: cron_expr.to_string(),
            timezone: "UTC".to_string(),
            enabled,
            action_template: acteon_core::RecurringActionTemplate {
                provider: "webhook".to_string(),
                action_type: "send_digest".to_string(),
                payload: serde_json::json!({"url": "https://example.com/hook"}),
                metadata: std::collections::HashMap::new(),
                dedup_key: None,
            },
            created_at: now - chrono::Duration::hours(1),
            updated_at: now,
            last_executed_at: None,
            next_execution_at: None,
            ends_at: None,
            max_executions: None,
            execution_count: 0,
            description: None,
            labels: std::collections::HashMap::new(),
            overlap_policy: acteon_core::OverlapPolicy::default(),
            last_execution_id: None,
        }
    }

    #[test]
    fn recurring_action_config_defaults() {
        let config = BackgroundConfig::default();
        assert!(!config.enable_recurring_actions);
        assert_eq!(config.recurring_check_interval, Duration::from_secs(60));
        assert_eq!(config.recurring_claim_ttl(), Duration::from_secs(150));

        let fast_polling_config = BackgroundConfig {
            recurring_check_interval: Duration::from_millis(50),
            ..BackgroundConfig::default()
        };
        assert_eq!(
            fast_polling_config.recurring_claim_ttl(),
            Duration::from_millis(30_100)
        );
    }

    #[tokio::test]
    async fn recurring_active_gauge_tracks_pending_count() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let metrics = Arc::new(GatewayMetrics::default());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Index three pending recurring actions across two tenants — none of
        // them are due yet, but the gauge should still see them.
        let future = Utc::now() + chrono::Duration::hours(1);
        for (id, t) in [("rec-a", "t1"), ("rec-b", "t1"), ("rec-c", "t2")] {
            let pending_key = StateKey::new(namespace, t, KeyKind::PendingRecurring, id);
            state
                .set(&pending_key, &future.timestamp_millis().to_string(), None)
                .await
                .unwrap();
            state
                .index_timeout(&pending_key, future.timestamp_millis())
                .await
                .unwrap();
        }

        let (rec_tx, _rec_rx) = mpsc::channel(10);
        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::clone(&metrics))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                namespace: namespace.to_owned(),
                tenant: tenant.to_owned(),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move { processor.run().await });

        // Poll until the worker has refreshed the gauge at least once.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if metrics.snapshot().recurring_active == 3 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "gauge never reached 3, last value = {}",
                    metrics.snapshot().recurring_active
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    async fn read_recurring_counter(state: &dyn StateStore) -> i64 {
        state
            .get(&acteon_state::recurring_active_counter_key())
            .await
            .unwrap()
            .map_or(0, |v| v.parse().unwrap())
    }

    #[tokio::test]
    async fn recurring_active_counter_tracks_membership_churn() {
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let future = (Utc::now() + chrono::Duration::hours(1)).timestamp_millis();
        let pk = |id: &str| StateKey::new("ns", "t", KeyKind::PendingRecurring, id);

        // Insert five distinct entries (as CRUD create would).
        for id in ["a", "b", "c", "d", "e"] {
            acteon_state::set_pending_recurring(state.as_ref(), &pk(id), future)
                .await
                .unwrap();
        }
        assert_eq!(read_recurring_counter(state.as_ref()).await, 5);

        // Re-arming existing entries (worker/consumer post-dispatch) must NOT
        // change the count.
        for id in ["a", "b", "c", "d", "e"] {
            acteon_state::set_pending_recurring(state.as_ref(), &pk(id), future + 1)
                .await
                .unwrap();
        }
        assert_eq!(read_recurring_counter(state.as_ref()).await, 5);

        // Remove two (delete/pause); removing an absent key is a no-op.
        acteon_state::remove_pending_recurring(state.as_ref(), &pk("a"))
            .await
            .unwrap();
        acteon_state::remove_pending_recurring(state.as_ref(), &pk("b"))
            .await
            .unwrap();
        acteon_state::remove_pending_recurring(state.as_ref(), &pk("a"))
            .await
            .unwrap();
        acteon_state::remove_pending_recurring(state.as_ref(), &pk("missing"))
            .await
            .unwrap();
        assert_eq!(read_recurring_counter(state.as_ref()).await, 3);

        // Counter equals ground truth.
        let scanned = state
            .scan_keys_by_kind(KeyKind::PendingRecurring)
            .await
            .unwrap()
            .len();
        assert_eq!(scanned, 3);
    }

    #[tokio::test]
    async fn recurring_active_gauge_reads_counter_without_scanning() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let metrics = Arc::new(GatewayMetrics::default());
        let future = (Utc::now() + chrono::Duration::hours(1)).timestamp_millis();
        let pk = |id: &str| StateKey::new("ns", "t", KeyKind::PendingRecurring, id);

        // Seed three via the maintained helpers.
        for id in ["a", "b", "c"] {
            acteon_state::set_pending_recurring(state.as_ref(), &pk(id), future)
                .await
                .unwrap();
        }

        let (rec_tx, _rec_rx) = mpsc::channel(10);
        let (mut processor, _shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::clone(&metrics))
            .config(BackgroundConfig {
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        // Tick 0 completes a bounded traversal for this small population.
        processor.refresh_recurring_active_gauge().await;
        assert_eq!(metrics.snapshot().recurring_active, 3);
        assert_eq!(read_recurring_counter(state.as_ref()).await, 3);

        // Churn WITHOUT a scan: add two, remove one → durable counter = 4.
        acteon_state::set_pending_recurring(state.as_ref(), &pk("d"), future)
            .await
            .unwrap();
        acteon_state::set_pending_recurring(state.as_ref(), &pk("e"), future)
            .await
            .unwrap();
        acteon_state::remove_pending_recurring(state.as_ref(), &pk("a"))
            .await
            .unwrap();
        assert_eq!(read_recurring_counter(state.as_ref()).await, 4);

        // Tick 1 → steady-state path: reads the counter (no scan) → gauge = 4.
        processor.refresh_recurring_active_gauge().await;
        assert_eq!(metrics.snapshot().recurring_active, 4);
    }

    #[tokio::test]
    async fn recurring_reconciliation_spans_bounded_turns() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let metrics = Arc::new(GatewayMetrics::default());
        let future = (Utc::now() + chrono::Duration::hours(1)).timestamp_millis();
        for id in ["a", "b", "c", "d", "e"] {
            acteon_state::set_pending_recurring(
                state.as_ref(),
                &StateKey::new("ns", "t", KeyKind::PendingRecurring, id),
                future,
            )
            .await
            .unwrap();
        }
        state
            .set(&acteon_state::recurring_active_counter_key(), "99", None)
            .await
            .unwrap();

        let (rec_tx, _rec_rx) = mpsc::channel(10);
        let (mut processor, _shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::clone(&metrics))
            .config(BackgroundConfig {
                recovery_budget: ScanBudget {
                    max_records: 2,
                    max_pages: 1,
                    page_size: 2,
                    max_duration: Duration::from_secs(1),
                },
                enable_recurring_actions: true,
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        processor.refresh_recurring_active_gauge().await;
        assert_eq!(read_recurring_counter(state.as_ref()).await, 99);
        assert_eq!(metrics.snapshot().recurring_active, 99);
        processor.refresh_recurring_active_gauge().await;
        assert_eq!(read_recurring_counter(state.as_ref()).await, 99);
        processor.refresh_recurring_active_gauge().await;
        assert_eq!(read_recurring_counter(state.as_ref()).await, 5);
        assert_eq!(metrics.snapshot().recurring_active, 5);
    }

    #[tokio::test]
    async fn group_sync_publishes_only_a_complete_bounded_snapshot() {
        let manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        for index in 0..5 {
            let key = format!("group-{index}");
            let group = EventGroup::new(
                key.clone(),
                key.clone(),
                Utc::now() + chrono::Duration::minutes(1),
            )
            .with_scope("ns", "tenant");
            state
                .set(
                    &StateKey::new("ns", "tenant", KeyKind::Group, &key),
                    &serde_json::to_string(&group).unwrap(),
                    None,
                )
                .await
                .unwrap();
        }
        let (mut processor, _shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                recovery_budget: ScanBudget {
                    max_records: 2,
                    max_pages: 1,
                    page_size: 2,
                    max_duration: Duration::from_secs(1),
                },
                ..BackgroundConfig::default()
            })
            .group_manager(Arc::clone(&manager))
            .state(state)
            .build()
            .unwrap();

        processor.sync_groups_from_store_bounded().await.unwrap();
        assert!(manager.get_group("group-0").is_none());
        processor.sync_groups_from_store_bounded().await.unwrap();
        assert!(manager.get_group("group-0").is_none());
        processor.sync_groups_from_store_bounded().await.unwrap();
        assert!(manager.get_group("group-0").is_some());
        assert!(manager.get_group("group-4").is_some());
    }

    #[tokio::test]
    async fn builder_with_recurring_channel() {
        let group_manager = Arc::new(GroupManager::new());
        let state = Arc::new(MemoryStateStore::new());
        let (rec_tx, _rec_rx) = mpsc::channel(10);

        let result = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(100),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(state)
            .recurring_action_channel(rec_tx)
            .build();

        assert!(
            result.is_ok(),
            "builder with recurring channel should succeed"
        );
    }

    #[tokio::test]
    async fn dispatches_due_recurring_action() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Store an enabled recurring action.
        let recurring_id = "rec-due-001";
        let recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "*/5 * * * *", true);

        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        // Index in pending_recurring with a past-due timestamp.
        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        // Build processor with recurring action channel.
        let (rec_tx, mut rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Wait for the recurring action event.
        let event = tokio::time::timeout(Duration::from_secs(2), rec_rx.recv())
            .await
            .expect("should receive recurring action event within timeout");
        assert!(event.is_some(), "event should not be None");

        let event = event.unwrap();
        assert_eq!(event.recurring_id, recurring_id);
        assert_eq!(event.namespace, namespace);
        assert_eq!(event.tenant, tenant);
        assert_eq!(event.recurring_action.cron_expr, "*/5 * * * *");
        assert!(event.recurring_action.enabled);

        // The recurring action definition should still exist (not deleted after dispatch).
        let data = state.get(&rec_key).await.unwrap();
        assert!(
            data.is_some(),
            "recurring action definition should persist after dispatch"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn recurring_reindexes_to_next_occurrence_before_dispatch() {
        // The worker must advance the pending/timeout index to the NEXT
        // occurrence BEFORE handing off the dispatch, so a dispatch that
        // outlives the claim TTL cannot be re-polled and double-dispatched.
        // No consumer runs in this test, so only the worker's pre-arm can
        // move the index off the original past-due timestamp.
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        let recurring_id = "rec-rearm-001";
        let recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "*/5 * * * *", true);
        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);
        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();
        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Drain the dispatch event (proves the worker reached the hand-off).
        let event = tokio::time::timeout(Duration::from_secs(2), rec_rx.recv())
            .await
            .expect("should receive a recurring event")
            .expect("event present");
        assert_eq!(event.recurring_id, recurring_id);

        // The pending index must now point to a FUTURE occurrence. Before the
        // fix it would still be the original past-due timestamp (no consumer
        // re-indexes here), leaving the same occurrence eligible for re-poll.
        let now_ms = Utc::now().timestamp_millis();
        let pending_val = state
            .get(&pending_key)
            .await
            .unwrap()
            .expect("pending key should persist (action repeats)");
        let armed_ms: i64 = pending_val
            .parse()
            .expect("pending value is a millis timestamp");
        assert!(
            armed_ms > now_ms,
            "pending index must be re-armed to the next occurrence, got {armed_ms} <= {now_ms}"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn recurring_drops_index_on_final_occurrence() {
        // When this dispatch is the last allowed (execution_count + 1 == max),
        // the worker must DROP the index rather than re-arm — otherwise a
        // consumer crash would leave a post-final occurrence armed and over-fire
        // it once beyond max_executions.
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        let recurring_id = "rec-final-001";
        let mut recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "*/5 * * * *", true);
        recurring.max_executions = Some(1);
        recurring.execution_count = 0; // this dispatch is the 1st and final one
        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);
        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();
        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        let event = tokio::time::timeout(Duration::from_secs(2), rec_rx.recv())
            .await
            .expect("should receive a recurring event")
            .expect("event present");
        assert_eq!(event.recurring_id, recurring_id);

        // The final occurrence must have removed the pending key (not re-armed),
        // so no post-final occurrence can be polled even if the consumer crashes.
        let pending_val = state.get(&pending_key).await.unwrap();
        assert!(
            pending_val.is_none(),
            "final occurrence must drop the pending index, got {pending_val:?}"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn skips_disabled_recurring_action() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Store a disabled recurring action.
        let recurring_id = "rec-disabled-001";
        let recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "*/5 * * * *", false);

        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        // Index in pending_recurring with a past-due timestamp.
        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Should NOT receive any event because action is disabled.
        let result = tokio::time::timeout(Duration::from_millis(300), rec_rx.recv()).await;
        assert!(
            result.is_err(),
            "should NOT receive event for disabled recurring action"
        );

        // Pending index should be cleaned up.
        let pending_data = state.get(&pending_key).await.unwrap();
        assert!(
            pending_data.is_none(),
            "pending index should be cleaned up for disabled action"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn retention_reaper_cleans_up_expired_data() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let metrics = Arc::new(GatewayMetrics::default());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // 1. Create a retention policy.
        let policy = acteon_core::RetentionPolicy {
            timeline_ttl_seconds: None,
            cdc_ledger_ttl_seconds: None,
            cdc_archive_ttl_seconds: None,
            id: "ret-001".into(),
            namespace: namespace.into(),
            tenant: tenant.into(),
            enabled: true,
            audit_ttl_seconds: Some(3600),
            state_ttl_seconds: Some(3600), // 1 hour
            event_ttl_seconds: Some(3600), // 1 hour
            compliance_hold: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            description: None,
            labels: HashMap::new(),
        };
        let policy_key = StateKey::new("_system", "_retention", KeyKind::Retention, "ret-001");
        state
            .set(&policy_key, &serde_json::to_string(&policy).unwrap(), None)
            .await
            .unwrap();

        // 2. Create an expired chain.
        let expired_ts = (Utc::now() - chrono::Duration::seconds(7200)).to_rfc3339();
        let expired_chain = serde_json::json!({
            "id": "chain-expired",
            "status": "completed",
            "started_at": expired_ts,
            "updated_at": expired_ts,
        });
        let expired_chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, "chain-expired");
        state
            .set(
                &expired_chain_key,
                &serde_json::to_string(&expired_chain).unwrap(),
                None,
            )
            .await
            .unwrap();

        // 3. Create a fresh chain (should NOT be deleted).
        let fresh_ts = Utc::now().to_rfc3339();
        let fresh_chain = serde_json::json!({
            "id": "chain-fresh",
            "status": "completed",
            "started_at": fresh_ts,
            "updated_at": fresh_ts,
        });
        let fresh_chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, "chain-fresh");
        state
            .set(
                &fresh_chain_key,
                &serde_json::to_string(&fresh_chain).unwrap(),
                None,
            )
            .await
            .unwrap();

        // 4. Create an active chain (should NOT be deleted regardless of age).
        let active_chain = serde_json::json!({
            "id": "chain-active",
            "status": "running",
            "started_at": expired_ts,
        });
        let active_chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, "chain-active");
        state
            .set(
                &active_chain_key,
                &serde_json::to_string(&active_chain).unwrap(),
                None,
            )
            .await
            .unwrap();

        // 5. Create an expired event state.
        let expired_event = serde_json::json!({
            "id": "event-expired",
            "state": "resolved",
            "updated_at": expired_ts,
        });
        let expired_event_key =
            StateKey::new(namespace, tenant, KeyKind::EventState, "event-expired");
        state
            .set(
                &expired_event_key,
                &serde_json::to_string(&expired_event).unwrap(),
                None,
            )
            .await
            .unwrap();

        // 6. Run the reaper.
        let mut processor = BackgroundProcessor::new(
            BackgroundConfig {
                enable_retention_reaper: true,
                retention_check_interval: Duration::from_secs(3600),
                ..BackgroundConfig::default()
            },
            group_manager,
            Arc::clone(&state),
            Arc::clone(&metrics),
            Vec::new(),
            mpsc::channel(1).1,
        );

        processor.run_retention_reaper().await.unwrap();

        // 7. Verify results.
        assert!(
            state.get(&expired_chain_key).await.unwrap().is_none(),
            "expired chain should be deleted"
        );
        assert!(
            state.get(&fresh_chain_key).await.unwrap().is_some(),
            "fresh chain should remain"
        );
        assert!(
            state.get(&active_chain_key).await.unwrap().is_some(),
            "active chain should remain"
        );
        assert!(
            state.get(&expired_event_key).await.unwrap().is_none(),
            "expired event state should be deleted"
        );

        let snap = metrics.snapshot();
        assert_eq!(snap.retention_deleted_state, 2);
        assert_eq!(snap.retention_errors, 0);
        assert_eq!(snap.retention_skipped_compliance, 0);
    }

    #[tokio::test]
    async fn retention_reaper_respects_compliance_hold() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let metrics = Arc::new(GatewayMetrics::default());
        let namespace = "test-ns";
        let tenant = "compliance-tenant";

        // 1. Create a retention policy with compliance_hold = true.
        let policy = acteon_core::RetentionPolicy {
            timeline_ttl_seconds: None,
            cdc_ledger_ttl_seconds: None,
            cdc_archive_ttl_seconds: None,
            id: "ret-compliance".into(),
            namespace: namespace.into(),
            tenant: tenant.into(),
            enabled: true,
            audit_ttl_seconds: Some(3600),
            state_ttl_seconds: Some(3600),
            event_ttl_seconds: Some(3600),
            compliance_hold: true, // <-- HOLD
            created_at: Utc::now(),
            updated_at: Utc::now(),
            description: None,
            labels: HashMap::new(),
        };
        let policy_key = StateKey::new("_system", "_retention", KeyKind::Retention, "ret-comp");
        state
            .set(&policy_key, &serde_json::to_string(&policy).unwrap(), None)
            .await
            .unwrap();

        // 2. Create an expired chain.
        let expired_ts = (Utc::now() - chrono::Duration::seconds(7200)).to_rfc3339();
        let expired_chain = serde_json::json!({
            "id": "chain-compliance",
            "status": "completed",
            "started_at": expired_ts,
        });
        let expired_chain_key =
            StateKey::new(namespace, tenant, KeyKind::Chain, "chain-compliance");
        state
            .set(
                &expired_chain_key,
                &serde_json::to_string(&expired_chain).unwrap(),
                None,
            )
            .await
            .unwrap();

        // 3. Run the reaper.
        let mut processor = BackgroundProcessor::new(
            BackgroundConfig {
                enable_retention_reaper: true,
                retention_check_interval: Duration::from_secs(3600),
                ..BackgroundConfig::default()
            },
            group_manager,
            Arc::clone(&state),
            Arc::clone(&metrics),
            Vec::new(),
            mpsc::channel(1).1,
        );

        processor.run_retention_reaper().await.unwrap();

        // 4. Verify results: chain should still be there.
        assert!(
            state.get(&expired_chain_key).await.unwrap().is_some(),
            "chain on compliance hold should NOT be deleted"
        );

        let snap = metrics.snapshot();
        assert_eq!(snap.retention_deleted_state, 0);
        assert_eq!(snap.retention_skipped_compliance, 1);
    }

    #[tokio::test]
    async fn stale_task_reaper_fails_zombie_tasks() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let metrics = Arc::new(GatewayMetrics::default());

        // A zombie: non-terminal, last progress two hours ago, 60s TTL.
        let mut zombie = acteon_core::Task::new("zombie", "ns", "tn");
        zombie.last_progress_at = Some(Utc::now() - chrono::Duration::hours(2));
        zombie.working_ttl_ms = 60_000;
        let zombie_key = StateKey::new("ns", "tn", KeyKind::A2aTask, "zombie");
        state
            .set(&zombie_key, &serde_json::to_string(&zombie).unwrap(), None)
            .await
            .unwrap();

        // A fresh task: progress just now, well within its TTL.
        let fresh = acteon_core::Task::new("fresh", "ns", "tn");
        let fresh_key = StateKey::new("ns", "tn", KeyKind::A2aTask, "fresh");
        state
            .set(&fresh_key, &serde_json::to_string(&fresh).unwrap(), None)
            .await
            .unwrap();

        let mut processor = BackgroundProcessor::new(
            BackgroundConfig {
                enable_stale_task_reaper: true,
                stale_task_check_interval: Duration::from_secs(60),
                ..BackgroundConfig::default()
            },
            group_manager,
            Arc::clone(&state),
            Arc::clone(&metrics),
            Vec::new(),
            mpsc::channel(1).1,
        );

        processor.run_stale_task_reaper().await.unwrap();

        // The zombie was transitioned to Failed.
        let raw = state.get(&zombie_key).await.unwrap().unwrap();
        let reaped = crate::task_engine::decode_persisted_task(&raw).unwrap();
        assert_eq!(reaped.status.state, acteon_core::TaskState::Failed);

        // The fresh task was left untouched.
        let raw = state.get(&fresh_key).await.unwrap().unwrap();
        let kept = crate::task_engine::decode_persisted_task(&raw).unwrap();
        assert_eq!(kept.status.state, acteon_core::TaskState::Submitted);

        let snap = metrics.snapshot();
        assert_eq!(snap.stale_tasks_reaped, 1);
        assert_eq!(snap.stale_task_reaper_errors, 0);
    }

    #[tokio::test]
    async fn skips_expired_recurring_action() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Store a recurring action that has already expired (ends_at in the past).
        let recurring_id = "rec-expired-001";
        let mut recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "*/5 * * * *", true);
        recurring.ends_at = Some(Utc::now() - chrono::Duration::hours(1));

        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Should NOT receive any event because action has expired.
        let result = tokio::time::timeout(Duration::from_millis(300), rec_rx.recv()).await;
        assert!(
            result.is_err(),
            "should NOT receive event for expired recurring action"
        );

        // Pending index should be cleaned up.
        let pending_data = state.get(&pending_key).await.unwrap();
        assert!(
            pending_data.is_none(),
            "pending index should be cleaned up for expired action"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn no_channel_skips_recurring_processing() {
        let group_manager = Arc::new(GroupManager::new());
        let state = Arc::new(MemoryStateStore::new());

        // Enable recurring actions but do NOT set a channel.
        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(state)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Should not panic or error even without a channel.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let _ = shutdown_tx.send(()).await;
        let result = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(result.is_ok(), "processor should stop cleanly");
    }

    #[tokio::test]
    async fn recurring_skips_recently_executed() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Store a recurring action that was executed very recently (1 second ago).
        let recurring_id = "rec-recent-001";
        let mut recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "*/5 * * * *", true);
        recurring.last_executed_at = Some(Utc::now() - chrono::Duration::seconds(1));

        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Should NOT dispatch because last_executed_at is within 5 seconds.
        let result = tokio::time::timeout(Duration::from_millis(300), rec_rx.recv()).await;
        assert!(
            result.is_err(),
            "should NOT dispatch recently-executed recurring action"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn recurring_deleted_definition_cleans_up_pending() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        // Do NOT store a RecurringAction definition, only the pending index.
        // This simulates an orphaned pending entry (definition was deleted).
        let recurring_id = "rec-orphan-001";
        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Should NOT receive any event because the definition doesn't exist.
        let result = tokio::time::timeout(Duration::from_millis(300), rec_rx.recv()).await;
        assert!(
            result.is_err(),
            "should NOT dispatch when definition is missing"
        );

        // Pending index should be cleaned up (orphan removal).
        let pending_data = state.get(&pending_key).await.unwrap();
        assert!(
            pending_data.is_none(),
            "orphaned pending index should be cleaned up"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    /// Two skip paths and one error path in the recurring worker all
    /// used to silently ignore their events instead of incrementing
    /// the corresponding gateway counter. Operators wiring up
    /// `acteon_recurring_errors_total` alerts were seeing a flat
    /// line even when deserialization was failing. Regression-test
    /// the wiring by loading a mix of pending keys and asserting
    /// the counters tick.
    #[tokio::test]
    async fn recurring_skip_and_error_paths_increment_metrics() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";
        let metrics = Arc::new(GatewayMetrics::default());

        // Case 1 — disabled action: should increment recurring_skipped.
        let disabled_id = "rec-skip-disabled";
        let disabled = make_test_recurring_action(
            disabled_id,
            namespace,
            tenant,
            "*/5 * * * *",
            false, // enabled=false -> should_skip=true
        );
        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, disabled_id);
        state
            .set(&rec_key, &serde_json::to_string(&disabled).unwrap(), None)
            .await
            .unwrap();
        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, disabled_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        // Case 2 — malformed state value: should_json::from_str fails,
        // increments recurring_errors.
        let corrupt_id = "rec-err-corrupt";
        let rec_key2 = StateKey::new(namespace, tenant, KeyKind::RecurringAction, corrupt_id);
        state.set(&rec_key2, "{not-valid-json", None).await.unwrap();
        let pending_key2 = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, corrupt_id);
        state
            .set(
                &pending_key2,
                &past_due.timestamp_millis().to_string(),
                None,
            )
            .await
            .unwrap();
        state
            .index_timeout(&pending_key2, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, _rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::clone(&metrics))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        // Give the processor one cycle to drain both pending entries.
        tokio::time::sleep(Duration::from_millis(250)).await;

        let snap = metrics.snapshot();
        assert!(
            snap.recurring_skipped >= 1,
            "disabled action should increment recurring_skipped; got snap={snap:?}"
        );
        assert!(
            snap.recurring_errors >= 1,
            "malformed state should increment recurring_errors; got snap={snap:?}"
        );

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }

    #[tokio::test]
    async fn dispatches_recurring_preserves_template_fields() {
        let group_manager = Arc::new(GroupManager::new());
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let namespace = "test-ns";
        let tenant = "test-tenant";

        let recurring_id = "rec-template-001";
        let mut recurring =
            make_test_recurring_action(recurring_id, namespace, tenant, "0 9 * * MON-FRI", true);
        recurring.action_template.provider = "email".to_string();
        recurring.action_template.action_type = "weekly_report".to_string();
        recurring.action_template.payload =
            serde_json::json!({"report_type": "weekly", "format": "pdf"});
        recurring
            .action_template
            .metadata
            .insert("team".to_string(), "engineering".to_string());
        recurring.description = Some("Weekly engineering report".to_string());
        recurring
            .labels
            .insert("env".to_string(), "production".to_string());
        recurring.execution_count = 42;

        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        state
            .set(&rec_key, &serde_json::to_string(&recurring).unwrap(), None)
            .await
            .unwrap();

        let past_due = Utc::now() - chrono::Duration::seconds(10);
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        state
            .set(&pending_key, &past_due.timestamp_millis().to_string(), None)
            .await
            .unwrap();
        state
            .index_timeout(&pending_key, past_due.timestamp_millis())
            .await
            .unwrap();

        let (rec_tx, mut rec_rx) = mpsc::channel(10);

        let (mut processor, shutdown_tx) = BackgroundProcessorBuilder::new()
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_group_flush: false,
                enable_timeout_processing: false,
                enable_approval_retry: false,
                enable_chain_advancement: false,
                enable_scheduled_actions: false,
                enable_recurring_actions: true,
                recurring_check_interval: Duration::from_millis(50),
                ..BackgroundConfig::default()
            })
            .group_manager(group_manager)
            .state(Arc::clone(&state))
            .recurring_action_channel(rec_tx)
            .build()
            .unwrap();

        let handle = tokio::spawn(async move {
            processor.run().await;
        });

        let event = tokio::time::timeout(Duration::from_secs(2), rec_rx.recv())
            .await
            .expect("should receive event within timeout");
        let event = event.unwrap();

        // Verify all template fields are preserved through serialization roundtrip.
        assert_eq!(event.recurring_action.action_template.provider, "email");
        assert_eq!(
            event.recurring_action.action_template.action_type,
            "weekly_report"
        );
        assert_eq!(
            event.recurring_action.action_template.payload,
            serde_json::json!({"report_type": "weekly", "format": "pdf"})
        );
        assert_eq!(
            event.recurring_action.action_template.metadata.get("team"),
            Some(&"engineering".to_string())
        );
        assert_eq!(
            event.recurring_action.description.as_deref(),
            Some("Weekly engineering report")
        );
        assert_eq!(
            event.recurring_action.labels.get("env"),
            Some(&"production".to_string())
        );
        assert_eq!(event.recurring_action.execution_count, 42);

        let _ = shutdown_tx.send(()).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
    }
}
