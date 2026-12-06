use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use acteon_core::{
    Artifact, PushDeliveryDlqEntry, Task, TaskMessage, TaskPushNotificationConfig, TaskState,
};

use super::{
    DURABLE_TASK_RECORD_VERSION, MAX_DURABLE_TASK_CALLBACKS, MAX_DURABLE_TASK_DEAD_LETTERS,
    MAX_DURABLE_TASK_EVENTS, TaskEngineError,
};

/// Backend-neutral task envelope. The public A2A [`Task`] remains the wire
/// projection; this record is private storage state that can grow delivery
/// cursors, leases, and an ordered mutation log without changing that API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DurableTaskRecord {
    record_version: u32,
    pub(super) task: Task,
    #[serde(default)]
    pub(super) delivery: DurableTaskDelivery,
}

/// Reserved delivery state for the ordered outbox phases. Keeping it in the
/// v1 envelope now proves that every task mutation preserves private state.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DurableTaskDelivery {
    /// True after standalone `A2aTaskPushConfig` rows have been examined and
    /// imported. New tasks set this immediately; legacy task rows begin false.
    #[serde(default)]
    pub(super) legacy_config_scan_complete: bool,
    /// Content digests for callbacks imported from standalone rows and still
    /// owned by the mixed-version compatibility bridge. Native envelope CRUD
    /// removes an ID from this map. Retaining this provenance until reviewed
    /// cutover makes old-writer deletes distinguishable from native configs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) legacy_config_imports: BTreeMap<String, String>,
    /// IDs whose standalone representation lost authority because native
    /// envelope CRUD edited or deleted the callback. An ID may remain here as
    /// a tombstone until reviewed cutover, preventing stale source rows from
    /// resurrecting a native delete.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) legacy_config_native_overrides: BTreeSet<String>,
    #[serde(default)]
    pub(super) next_sequence: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) events: Vec<DurableTaskEvent>,
    /// Governed callback configurations and their ordered acknowledgement
    /// cursors. Configuration identity and delivery progress share the Task CAS.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) callbacks: BTreeMap<String, DurableTaskCallback>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) dead_letters: Vec<PushDeliveryDlqEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DurableTaskCallback {
    pub(super) config: TaskPushNotificationConfig,
    pub(super) acknowledged_sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) lease: Option<DurableTaskDeliveryLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) next_attempt_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub(super) attempts: u32,
    #[serde(default)]
    pub(super) blocked: bool,
}

impl DurableTaskCallback {
    pub(super) fn new(config: TaskPushNotificationConfig, acknowledged_sequence: u64) -> Self {
        Self {
            config,
            acknowledged_sequence,
            lease: None,
            next_attempt_at: None,
            attempts: 0,
            blocked: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DurableTaskDeliveryLease {
    pub(super) lease_id: String,
    pub(super) worker_id: String,
    pub(super) sequence: u64,
    pub(super) event_id: String,
    pub(super) attempt: u32,
    pub(super) claimed_at: DateTime<Utc>,
    pub(super) expires_at: DateTime<Utc>,
}

/// Fenced ownership of one callback's next ordered event. The lease ID must be
/// presented to acknowledge or fail the delivery.
#[derive(Clone)]
pub struct TaskPushDeliveryClaim {
    pub task_id: String,
    pub config: TaskPushNotificationConfig,
    pub sequence: u64,
    pub event_id: String,
    pub occurred_at: DateTime<Utc>,
    pub payload: serde_json::Value,
    pub attempt: u32,
    pub lease_id: String,
    pub lease_expires_at: DateTime<Utc>,
}

/// Repairable state-backend wake-up hint for a Task with callback work. The
/// Task envelope remains authoritative; stale or missing hints are safe and
/// are corrected by bounded Task-page repair.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskPushReadyHint {
    pub namespace: String,
    pub tenant: String,
    pub task_id: String,
    pub ready_at: DateTime<Utc>,
}

/// Operator disposition for a callback event parked in durable dead-letter
/// state. Retry preserves the callback cursor; discard advances it exactly
/// once so later events may continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushDeadLetterResolution {
    Retry,
    Discard,
}

impl std::fmt::Debug for DurableTaskCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableTaskCallback")
            .field("config", &self.config)
            .field("acknowledged_sequence", &self.acknowledged_sequence)
            .field("lease", &self.lease)
            .field("next_attempt_at", &self.next_attempt_at)
            .field("attempts", &self.attempts)
            .field("blocked", &self.blocked)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DurableTaskEvent {
    pub(super) sequence: u64,
    pub(super) event_id: String,
    pub(super) occurred_at: DateTime<Utc>,
    pub(super) payload: serde_json::Value,
}

impl DurableTaskDelivery {
    pub(super) fn ready_at(&self, immediate_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.callbacks
            .values()
            .filter_map(|callback| {
                if callback.blocked
                    || !self.events.iter().any(|event| {
                        event.sequence == callback.acknowledged_sequence.saturating_add(1)
                    })
                {
                    return None;
                }
                Some(
                    callback
                        .lease
                        .as_ref()
                        .map(|lease| lease.expires_at)
                        .or(callback.next_attempt_at)
                        .unwrap_or(immediate_at),
                )
            })
            .min()
    }

    pub(super) fn validate_legacy_config_provenance(&self) -> Result<(), TaskEngineError> {
        if self.legacy_config_imports.iter().any(|(id, digest)| {
            !self.callbacks.contains_key(id)
                || digest.len() != 64
                || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(TaskEngineError::InvalidDurableRecord(
                "invalid legacy callback migration provenance".into(),
            ));
        }
        if self.legacy_config_native_overrides.len() > MAX_DURABLE_TASK_CALLBACKS
            || self
                .legacy_config_native_overrides
                .iter()
                .any(|id| id.is_empty() || self.legacy_config_imports.contains_key(id))
        {
            return Err(TaskEngineError::InvalidDurableRecord(
                "invalid native callback migration overrides".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn validate(&self, task: &Task) -> Result<(), TaskEngineError> {
        if self.callbacks.len() > MAX_DURABLE_TASK_CALLBACKS {
            return Err(TaskEngineError::InvalidDurableRecord(
                "callback configuration capacity exceeded".into(),
            ));
        }
        if self.dead_letters.len() > MAX_DURABLE_TASK_DEAD_LETTERS {
            return Err(TaskEngineError::InvalidDurableRecord(
                "callback dead-letter capacity exceeded".into(),
            ));
        }
        if self.events.len() > MAX_DURABLE_TASK_EVENTS {
            return Err(TaskEngineError::InvalidDurableRecord(
                "delivery event capacity exceeded".into(),
            ));
        }
        let mut previous = None;
        let mut ids = HashSet::with_capacity(self.events.len());
        for event in &self.events {
            if event.sequence == 0
                || event.sequence > self.next_sequence
                || previous.is_some_and(|value| event.sequence != value + 1)
                || !ids.insert(event.event_id.as_str())
                || uuid::Uuid::parse_str(&event.event_id).is_err()
                || event.occurred_at > task.updated_at
                || !valid_push_payload(&event.payload, &task.id, task.context_id.as_deref())
            {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "invalid ordered delivery event log".into(),
                ));
            }
            previous = Some(event.sequence);
        }
        for (id, callback) in &self.callbacks {
            if id != &callback.config.id
                || callback.config.task_id != task.id
                || callback.config.namespace != task.namespace
                || callback.config.tenant != task.tenant
                || callback.config.validate().is_err()
                || callback.acknowledged_sequence > self.next_sequence
            {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "invalid callback configuration or cursor".into(),
                ));
            }
            if callback.blocked && (callback.lease.is_some() || callback.next_attempt_at.is_some())
                || callback.lease.as_ref().is_some_and(|lease| {
                    lease.sequence != callback.acknowledged_sequence.saturating_add(1)
                        || lease.attempt != callback.attempts
                        || lease.claimed_at >= lease.expires_at
                        || uuid::Uuid::parse_str(&lease.lease_id).is_err()
                        || lease.worker_id.is_empty()
                        || !self.events.iter().any(|event| {
                            event.sequence == lease.sequence && event.event_id == lease.event_id
                        })
                })
                || callback.lease.is_some() && callback.next_attempt_at.is_some()
            {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "invalid callback lease or retry state".into(),
                ));
            }
        }
        self.validate_legacy_config_provenance()?;
        self.validate_dead_letters(task)?;
        if let Some(first) = self.events.first()
            && self
                .callbacks
                .values()
                .any(|callback| callback.acknowledged_sequence.saturating_add(1) < first.sequence)
        {
            return Err(TaskEngineError::InvalidDurableRecord(
                "delivery log skipped an unacknowledged callback event".into(),
            ));
        }
        if self.events.is_empty()
            && self
                .callbacks
                .values()
                .any(|callback| callback.acknowledged_sequence != self.next_sequence)
        {
            return Err(TaskEngineError::InvalidDurableRecord(
                "delivery log omitted an unacknowledged callback event".into(),
            ));
        }
        Ok(())
    }

    fn validate_dead_letters(&self, task: &Task) -> Result<(), TaskEngineError> {
        let mut ids = HashSet::with_capacity(self.dead_letters.len());
        for entry in &self.dead_letters {
            let valid_delivery_identity = match (entry.sequence, entry.event_id.as_deref()) {
                (Some(sequence), Some(event_id)) => {
                    sequence > 0 && uuid::Uuid::parse_str(event_id).is_ok()
                }
                (None, None) => true,
                _ => false,
            };
            if entry.task_id != task.id
                || entry.namespace != task.namespace
                || entry.tenant != task.tenant
                || uuid::Uuid::parse_str(&entry.id).is_err()
                || !ids.insert(entry.id.as_str())
                || !valid_delivery_identity
            {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "invalid callback dead letter".into(),
                ));
            }
        }
        if self.callbacks.iter().any(|(config_id, callback)| {
            callback.blocked
                && !self.dead_letters.iter().any(|entry| {
                    entry.config_id == *config_id
                        && entry.sequence == callback.acknowledged_sequence.checked_add(1)
                        && entry.event_id.as_ref().is_some_and(|event_id| {
                            self.events.iter().any(|event| {
                                Some(event.sequence) == entry.sequence
                                    && event.event_id == *event_id
                            })
                        })
                })
        }) {
            return Err(TaskEngineError::InvalidDurableRecord(
                "blocked callback has no matching dead letter".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn append(
        &mut self,
        event_id: String,
        occurred_at: DateTime<Utc>,
        payload: serde_json::Value,
    ) -> Result<(), TaskEngineError> {
        let acknowledged = self
            .callbacks
            .values()
            .map(|callback| callback.acknowledged_sequence)
            .min()
            .unwrap_or(self.next_sequence);
        self.events.retain(|event| event.sequence > acknowledged);
        if self.events.len() >= MAX_DURABLE_TASK_EVENTS {
            return Err(TaskEngineError::DeliveryLogFull);
        }
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or_else(|| TaskEngineError::InvalidDurableRecord("sequence exhausted".into()))?;
        self.events.push(DurableTaskEvent {
            sequence: self.next_sequence,
            event_id,
            occurred_at,
            payload,
        });
        Ok(())
    }

    pub(super) fn prune_acknowledged(&mut self) {
        let acknowledged = self
            .callbacks
            .values()
            .map(|callback| callback.acknowledged_sequence)
            .min()
            .unwrap_or(self.next_sequence);
        self.events.retain(|event| event.sequence > acknowledged);
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PersistedPushPayload {
    Status {
        #[serde(rename = "statusUpdate")]
        update: PersistedStatusUpdate,
    },
    Artifact {
        #[serde(rename = "artifactUpdate")]
        update: PersistedArtifactUpdate,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedStatusUpdate {
    task_id: String,
    #[serde(default)]
    context_id: Option<String>,
    status: PersistedProtocolStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedProtocolStatus {
    state: PersistedProtocolTaskState,
    #[serde(default)]
    message: Option<serde_json::Value>,
    timestamp: DateTime<Utc>,
}

#[derive(Deserialize)]
enum PersistedProtocolTaskState {
    #[serde(rename = "TASK_STATE_SUBMITTED")]
    Submitted,
    #[serde(rename = "TASK_STATE_WORKING")]
    Working,
    #[serde(rename = "TASK_STATE_COMPLETED")]
    Completed,
    #[serde(rename = "TASK_STATE_FAILED")]
    Failed,
    #[serde(rename = "TASK_STATE_CANCELED")]
    Canceled,
    #[serde(rename = "TASK_STATE_INPUT_REQUIRED")]
    InputRequired,
    #[serde(rename = "TASK_STATE_AUTH_REQUIRED")]
    AuthRequired,
    #[serde(rename = "TASK_STATE_REJECTED")]
    Rejected,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedArtifactUpdate {
    task_id: String,
    #[serde(default)]
    context_id: Option<String>,
    artifact: Artifact,
    append: bool,
    last_chunk: bool,
}

fn valid_push_payload(
    payload: &serde_json::Value,
    expected_task_id: &str,
    expected_context_id: Option<&str>,
) -> bool {
    match serde_json::from_value::<PersistedPushPayload>(payload.clone()) {
        Ok(PersistedPushPayload::Status { update }) => {
            update.task_id == expected_task_id
                && update.context_id.as_deref() == expected_context_id
                && update
                    .status
                    .message
                    .as_ref()
                    .is_none_or(serde_json::Value::is_object)
                && {
                    let _ = (&update.status.state, update.status.timestamp);
                    true
                }
        }
        Ok(PersistedPushPayload::Artifact { update }) => {
            update.task_id == expected_task_id
                && update.context_id.as_deref() == expected_context_id
                && update.artifact.validate().is_ok()
                && !update.append
                && {
                    let _ = update.last_chunk;
                    true
                }
        }
        Err(_) => false,
    }
}

/// Project one exact A2A 1.0 status-update callback payload. Both the durable
/// mutation log and the live compatibility worker use this function, keeping
/// delayed delivery and replay on the same wire representation.
pub fn project_task_status_push_payload(
    task: &Task,
    state: TaskState,
    timestamp: DateTime<Utc>,
) -> Result<serde_json::Value, TaskEngineError> {
    let mut status = task.status.clone();
    if status.state != state {
        status.state = state;
        status.message = None;
        status.timestamp = timestamp;
    }
    let mut status = serde_json::to_value(&status)?;
    let object = status.as_object_mut().ok_or_else(|| {
        TaskEngineError::InvalidDurableRecord("task status is not an object".into())
    })?;
    if let Some(state) = object.get_mut("state")
        && let Some(name) = state.as_str()
    {
        *state = serde_json::Value::String(format!("TASK_STATE_{}", name.to_ascii_uppercase()));
    }
    if let Some(message) = object
        .get_mut("message")
        .and_then(serde_json::Value::as_object_mut)
        && let Some(role) = message.get_mut("role")
        && let Some(name) = role.as_str()
    {
        *role = serde_json::Value::String(format!("ROLE_{}", name.to_ascii_uppercase()));
    }
    let mut update = serde_json::json!({
        "taskId": task.id,
        "status": status,
    });
    if let Some(context_id) = &task.context_id {
        update["contextId"] = serde_json::Value::String(context_id.clone());
    }
    Ok(serde_json::json!({"statusUpdate": update}))
}

/// Project one exact A2A 1.0 artifact-update callback payload from the durable
/// resolved artifact snapshot.
pub fn project_task_artifact_push_payload(
    task: &Task,
    artifact_id: &str,
    last_chunk: bool,
) -> Result<serde_json::Value, TaskEngineError> {
    let artifact = task
        .artifacts
        .iter()
        .find(|artifact| artifact.artifact_id == artifact_id)
        .ok_or_else(|| {
            TaskEngineError::InvalidDurableRecord(format!(
                "mutated artifact '{artifact_id}' is absent"
            ))
        })?;
    let mut update = serde_json::json!({
        "taskId": task.id,
        "artifact": artifact,
        "append": false,
        "lastChunk": last_chunk,
    });
    if let Some(context_id) = &task.context_id {
        update["contextId"] = serde_json::Value::String(context_id.clone());
    }
    Ok(serde_json::json!({"artifactUpdate": update}))
}

impl DurableTaskRecord {
    pub(super) fn new(task: Task) -> Self {
        Self {
            record_version: DURABLE_TASK_RECORD_VERSION,
            task,
            delivery: DurableTaskDelivery {
                legacy_config_scan_complete: true,
                ..DurableTaskDelivery::default()
            },
        }
    }

    pub(super) fn from_legacy(task: Task) -> Self {
        Self {
            record_version: DURABLE_TASK_RECORD_VERSION,
            task,
            delivery: DurableTaskDelivery::default(),
        }
    }

    pub(super) fn decode(raw: &str) -> Result<Self, TaskEngineError> {
        let value: serde_json::Value = serde_json::from_str(raw)?;
        if value.get("recordVersion").is_none() {
            // Rows written before the envelope rollout remain readable and
            // migrate atomically on their next successful task mutation.
            return Ok(Self::from_legacy(serde_json::from_value(value)?));
        }

        let record: Self = serde_json::from_value(value)?;
        if record.record_version != DURABLE_TASK_RECORD_VERSION {
            return Err(TaskEngineError::UnsupportedRecordVersion(
                record.record_version,
            ));
        }
        record.delivery.validate(&record.task)?;
        Ok(record)
    }

    pub(super) fn encode(&self) -> Result<String, TaskEngineError> {
        Ok(serde_json::to_string(self)?)
    }

    pub(super) fn ready_hint(&self) -> Option<TaskPushReadyHint> {
        self.delivery
            .ready_at(self.task.updated_at)
            .map(|ready_at| TaskPushReadyHint {
                namespace: self.task.namespace.clone(),
                tenant: self.task.tenant.clone(),
                task_id: self.task.id.clone(),
                ready_at,
            })
    }
}

pub(crate) fn decode_persisted_task(raw: &str) -> Result<Task, TaskEngineError> {
    Ok(DurableTaskRecord::decode(raw)?.task)
}

fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted = map
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json(value)))
                .collect();
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(canonical_json).collect())
        }
        scalar => scalar.clone(),
    }
}

pub(super) fn push_config_digest(
    config: &TaskPushNotificationConfig,
) -> Result<String, serde_json::Error> {
    let value = canonical_json(&serde_json::to_value(config)?);
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&value)?)))
}

pub(super) fn task_message_digest(message: &TaskMessage) -> Result<String, serde_json::Error> {
    let value = canonical_json(&serde_json::to_value(message)?);
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&value)?)))
}
