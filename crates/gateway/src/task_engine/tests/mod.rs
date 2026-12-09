use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use std::collections::BTreeMap;

use acteon_core::{
    DlqFailureKind, PushDeliveryDlqEntry, TaskPauseResolution, TaskPushNotificationConfig, TaskRole,
};

use super::*;
use acteon_core::{Artifact, TaskPart as Part, TaskRole as Role};
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation};
use acteon_state_memory::MemoryStateStore;

fn engine() -> TaskEngine {
    TaskEngine::new(Arc::new(MemoryStateStore::new()))
}

fn scope() -> TaskScope {
    TaskScope::new("agents", "demo")
}

fn sample_task(id: &str) -> Task {
    Task::new(id, "agents", "demo")
}

fn test_push_config(task: &Task, id: &str) -> TaskPushNotificationConfig {
    TaskPushNotificationConfig::new(
        id,
        &task.id,
        &task.namespace,
        &task.tenant,
        format!("https://{id}.example/a2a"),
    )
}

fn test_callback(task: &Task, acknowledged_sequence: u64) -> DurableTaskCallback {
    DurableTaskCallback::new(test_push_config(task, "callback"), acknowledged_sequence)
}

// --- Reference-graph validation ---

/// Create a task that optionally references one other task via a
/// single history message.
async fn create_with_ref(e: &TaskEngine, id: &str, refs_to: Option<&str>) {
    let mut t = sample_task(id);
    if let Some(r) = refs_to {
        let mut m = TaskMessage::text(format!("{id}-msg"), Role::Agent, "x");
        m.reference_task_ids = vec![r.to_string()];
        t.history.push(m);
    }
    e.create_task(t).await.unwrap();
}

// --- Stale-task reaper (fail_if_stale) ---

/// A task whose last progress is `age_secs` in the past with a
/// `ttl_ms` working TTL — stale once `age > ttl`.
fn aged_task(id: &str, age_secs: i64, ttl_ms: i64) -> Task {
    let mut t = sample_task(id);
    t.last_progress_at = Some(Utc::now() - chrono::Duration::seconds(age_secs));
    t.working_ttl_ms = ttl_ms;
    t
}

// --- Audit integration ---

use acteon_audit::store::AuditStore;
use acteon_audit::{AuditError, AuditPage, AuditQuery, AuditRecord};

/// In-memory `AuditStore` that just collects every record it is
/// handed, so a test can assert on what the engine emitted.
#[derive(Default)]
struct CollectingAudit {
    records: parking_lot::Mutex<Vec<AuditRecord>>,
}

impl CollectingAudit {
    fn records(&self) -> Vec<AuditRecord> {
        self.records.lock().clone()
    }
}

#[async_trait::async_trait]
impl AuditStore for CollectingAudit {
    async fn record(&self, entry: AuditRecord) -> Result<(), AuditError> {
        self.records.lock().push(entry);
        Ok(())
    }
    async fn get_by_action_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn get_by_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn query(&self, _: &AuditQuery) -> Result<AuditPage, AuditError> {
        Ok(AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }
    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        Ok(0)
    }
}

/// An audit backend that can be unavailable for a committed task
/// transition, then restored for recovery.
struct ToggleAudit {
    unavailable: AtomicBool,
    records: Mutex<HashMap<String, AuditRecord>>,
}

impl ToggleAudit {
    fn new() -> Self {
        Self {
            unavailable: AtomicBool::new(false),
            records: Mutex::new(HashMap::new()),
        }
    }

    fn set_unavailable(&self, unavailable: bool) {
        self.unavailable.store(unavailable, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl AuditStore for ToggleAudit {
    async fn record(&self, entry: AuditRecord) -> Result<(), AuditError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("synthetic audit outage".into()));
        }
        self.records.lock().unwrap().insert(entry.id.clone(), entry);
        Ok(())
    }

    async fn get_by_action_id(&self, action_id: &str) -> Result<Option<AuditRecord>, AuditError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("synthetic audit outage".into()));
        }
        Ok(self
            .records
            .lock()
            .unwrap()
            .values()
            .find(|record| record.action_id == action_id)
            .cloned())
    }

    async fn get_by_id(&self, id: &str) -> Result<Option<AuditRecord>, AuditError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("synthetic audit outage".into()));
        }
        Ok(self.records.lock().unwrap().get(id).cloned())
    }

    async fn query(&self, _: &AuditQuery) -> Result<AuditPage, AuditError> {
        Ok(AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }

    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        Ok(0)
    }
}

/// An audit store that always fails to record — proves an audit
/// write failure never fails the underlying mutation.
struct FailingAudit;

#[async_trait::async_trait]
impl AuditStore for FailingAudit {
    async fn record(&self, _: AuditRecord) -> Result<(), AuditError> {
        Err(AuditError::Storage("synthetic audit failure".into()))
    }
    async fn get_by_action_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn get_by_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn query(&self, _: &AuditQuery) -> Result<AuditPage, AuditError> {
        Ok(AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }
    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        Ok(0)
    }
}

fn audited_engine() -> (TaskEngine, Arc<CollectingAudit>) {
    let audit = Arc::new(CollectingAudit::default());
    let engine = TaskEngine::new(Arc::new(MemoryStateStore::new()))
        .with_audit(Arc::clone(&audit) as Arc<dyn AuditStore>);
    (engine, audit)
}

// --- Human-in-the-loop pauses (BusApproval generalization) ---

use acteon_core::BusApprovalStatus;

/// Read the persisted approval row for an id straight from the
/// engine's state store.
async fn stored_approval(e: &TaskEngine, approval_id: &str) -> Option<BusApproval> {
    let key = StateKey::new("agents", "demo", KeyKind::BusApproval, approval_id);
    let raw = e.state.get(&key).await.unwrap()?;
    Some(serde_json::from_str(&raw).unwrap())
}

/// Count the persisted `BusApproval` rows in the test scope.
async fn approval_row_count(e: &TaskEngine) -> usize {
    e.state
        .scan_keys("agents", "demo", KeyKind::BusApproval, None)
        .await
        .unwrap()
        .len()
}

/// Move a freshly-created task to `Working` — the only state A2A
/// allows `InputRequired` / `AuthRequired` to be entered from.
async fn working_task(e: &TaskEngine, id: &str) {
    e.create_task(sample_task(id)).await.unwrap();
    e.transition_task(&scope(), id, TaskState::Working, None)
        .await
        .unwrap();
}

fn authorization_requirement() -> TaskAuthorizationRequirement {
    TaskAuthorizationRequirement {
        verifier_id: "test-verifier".into(),
        verifier_revision: 1,
        authorization_request_id: "request-1".into(),
        recipient: acteon_core::PrincipalIdentity::new(
            "test-agent",
            acteon_core::PrincipalKind::Agent,
        )
        .unwrap(),
        credential_authority: "test-authority".into(),
        audience: "test-audience".into(),
        required_scopes: vec!["read".into()],
    }
}

fn input_response(task_id: &str, message_id: &str, text: &str) -> TaskMessage {
    let mut message = TaskMessage::text(message_id, TaskRole::User, text);
    message.task_id = Some(task_id.to_string());
    message
}

/// Build a user message scoped to a parent task — needed because
/// `append_history` runs `validate_in_task` against the parent id.
fn user_msg_in_task(message_id: &str, task_id: &str) -> TaskMessage {
    let mut m = TaskMessage::text(message_id.to_string(), acteon_core::TaskRole::User, "hi");
    m.task_id = Some(task_id.to_string());
    m
}

mod audit_pauses_and_sse;
mod graph_and_reaper;
mod lifecycle;
