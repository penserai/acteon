use serde::Deserialize;

/// Configuration for background processing (group flushing, timeouts).
#[derive(Debug, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct BackgroundProcessingConfig {
    /// Limits for each bounded recovery traversal.
    #[serde(default)]
    pub recovery: RecoveryScanConfig,
    /// Whether background processing is enabled.
    #[serde(default = "default_background_enabled")]
    pub enabled: bool,
    /// How often to check for ready groups (seconds).
    #[serde(default = "default_group_flush_interval")]
    pub group_flush_interval_seconds: u64,
    /// How often to check for state machine timeouts (seconds).
    #[serde(default = "default_timeout_check_interval")]
    pub timeout_check_interval_seconds: u64,
    /// How often to run cleanup tasks (seconds).
    #[serde(default = "default_cleanup_interval_bg")]
    pub cleanup_interval_seconds: u64,
    /// Whether to flush groups automatically.
    #[serde(default = "default_enable_group_flush")]
    pub enable_group_flush: bool,
    /// Whether to process state machine timeouts.
    #[serde(default = "default_enable_timeout_processing")]
    pub enable_timeout_processing: bool,
    /// Whether to retry failed approval notifications.
    #[serde(default = "default_enable_approval_retry")]
    pub enable_approval_retry: bool,
    /// Whether to process scheduled actions.
    #[serde(default)]
    pub enable_scheduled_actions: bool,
    /// How often to check for due scheduled actions (seconds).
    #[serde(default = "default_scheduled_check_interval")]
    pub scheduled_check_interval_seconds: u64,
    /// Whether to process recurring actions.
    #[serde(default)]
    pub enable_recurring_actions: bool,
    /// How often to check for due recurring actions (seconds).
    #[serde(default = "default_recurring_check_interval")]
    pub recurring_check_interval_seconds: u64,
    /// Maximum number of recurring actions per tenant.
    #[serde(default = "default_max_recurring_actions_per_tenant")]
    pub max_recurring_actions_per_tenant: usize,
    /// Whether to run the data retention reaper.
    #[serde(default)]
    pub enable_retention_reaper: bool,
    /// How often to run the data retention reaper (seconds).
    #[serde(default = "default_retention_check_interval")]
    pub retention_check_interval_seconds: u64,
    /// Whether to run the stale-task reaper.
    #[serde(default)]
    pub enable_stale_task_reaper: bool,
    /// How often to run the stale-task reaper (seconds).
    #[serde(default = "default_stale_task_check_interval")]
    pub stale_task_check_interval_seconds: u64,
    /// Whether to periodically sync templates from the state store.
    #[serde(default = "default_enable_template_sync")]
    pub enable_template_sync: bool,
    /// How often to sync templates from the state store (seconds).
    #[serde(default = "default_template_sync_interval")]
    pub template_sync_interval_seconds: u64,
    /// Whether to periodically sync silences from the state store.
    ///
    /// Required for HA deployments: silences created on one gateway
    /// instance must propagate to peer instances within the sync
    /// interval, otherwise an operator silencing an alert via one
    /// instance will see notifications continue to fire from its peers.
    #[serde(default = "default_enable_silence_sync")]
    pub enable_silence_sync: bool,
    /// How often to sync silences from the state store (seconds).
    #[serde(default = "default_silence_sync_interval")]
    pub silence_sync_interval_seconds: u64,
    /// Whether to periodically sync time intervals from the state store.
    /// Required for HA deployments so an interval created on one
    /// gateway becomes visible on its peers within the sync interval.
    #[serde(default = "default_enable_time_interval_sync")]
    pub enable_time_interval_sync: bool,
    /// How often to sync time intervals from the state store (seconds).
    #[serde(default = "default_time_interval_sync_interval")]
    pub time_interval_sync_interval_seconds: u64,
    /// Whether to periodically sync event groups from the state store.
    ///
    /// Required for HA deployments with persistent groups: without
    /// sync, a group flushed by instance A still appears pending on
    /// instance B's local cache. The per-flush CAS claim prevents
    /// double-fire, but sync keeps the local state eventually
    /// consistent with reality.
    #[serde(default = "default_enable_group_sync")]
    pub enable_group_sync: bool,
    /// How often to sync event groups from the state store (seconds).
    #[serde(default = "default_group_sync_interval")]
    pub group_sync_interval_seconds: u64,
    /// Namespace to scan for timeouts (required for timeout processing).
    #[serde(default)]
    pub namespace: String,
    /// Tenant to scan for timeouts (required for timeout processing).
    #[serde(default)]
    pub tenant: String,
}

impl Default for BackgroundProcessingConfig {
    fn default() -> Self {
        Self {
            recovery: RecoveryScanConfig::default(),
            enabled: default_background_enabled(),
            group_flush_interval_seconds: default_group_flush_interval(),
            timeout_check_interval_seconds: default_timeout_check_interval(),
            cleanup_interval_seconds: default_cleanup_interval_bg(),
            enable_group_flush: default_enable_group_flush(),
            enable_timeout_processing: default_enable_timeout_processing(),
            enable_approval_retry: default_enable_approval_retry(),
            enable_scheduled_actions: false,
            scheduled_check_interval_seconds: default_scheduled_check_interval(),
            enable_recurring_actions: false,
            recurring_check_interval_seconds: default_recurring_check_interval(),
            max_recurring_actions_per_tenant: default_max_recurring_actions_per_tenant(),
            enable_retention_reaper: false,
            retention_check_interval_seconds: default_retention_check_interval(),
            enable_stale_task_reaper: false,
            stale_task_check_interval_seconds: default_stale_task_check_interval(),
            enable_template_sync: default_enable_template_sync(),
            template_sync_interval_seconds: default_template_sync_interval(),
            enable_silence_sync: default_enable_silence_sync(),
            silence_sync_interval_seconds: default_silence_sync_interval(),
            enable_time_interval_sync: default_enable_time_interval_sync(),
            time_interval_sync_interval_seconds: default_time_interval_sync_interval(),
            enable_group_sync: default_enable_group_sync(),
            group_sync_interval_seconds: default_group_sync_interval(),
            namespace: String::new(),
            tenant: String::new(),
        }
    }
}

fn default_enable_silence_sync() -> bool {
    true
}

fn default_silence_sync_interval() -> u64 {
    10
}

fn default_enable_time_interval_sync() -> bool {
    true
}

fn default_time_interval_sync_interval() -> u64 {
    30
}

fn default_enable_group_sync() -> bool {
    true
}

fn default_group_sync_interval() -> u64 {
    30
}

fn default_retention_check_interval() -> u64 {
    3600
}

fn default_stale_task_check_interval() -> u64 {
    60
}

fn default_enable_template_sync() -> bool {
    true
}

fn default_template_sync_interval() -> u64 {
    30
}

fn default_background_enabled() -> bool {
    false
}

fn default_group_flush_interval() -> u64 {
    5
}

fn default_timeout_check_interval() -> u64 {
    10
}

fn default_cleanup_interval_bg() -> u64 {
    60
}

fn default_enable_group_flush() -> bool {
    true
}

fn default_enable_timeout_processing() -> bool {
    true
}

fn default_enable_approval_retry() -> bool {
    true
}

fn default_scheduled_check_interval() -> u64 {
    5
}

fn default_recurring_check_interval() -> u64 {
    60
}

fn default_max_recurring_actions_per_tenant() -> usize {
    100
}

/// Admission limits for bounded background discovery, separate from effect timeouts.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecoveryScanConfig {
    pub interval_ms: u64,
    pub max_records: usize,
    pub max_pages: usize,
    pub page_size: usize,
    pub max_duration_ms: u64,
}
impl Default for RecoveryScanConfig {
    fn default() -> Self {
        Self {
            interval_ms: 5_000,
            max_records: 64,
            max_pages: 2,
            page_size: 64,
            max_duration_ms: 2_000,
        }
    }
}
impl RecoveryScanConfig {
    #[must_use]
    pub fn budget(&self) -> acteon_state::scan::ScanBudget {
        acteon_state::scan::ScanBudget {
            max_records: self.max_records,
            max_pages: self.max_pages,
            page_size: self.page_size,
            max_duration: std::time::Duration::from_millis(self.max_duration_ms),
        }
    }
}
