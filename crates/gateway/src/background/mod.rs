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
mod tests;
