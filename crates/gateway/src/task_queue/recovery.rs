//! Rebuild queue discovery from authoritative records, then remove stale hints.

use acteon_state::{KeyKind, StateKey};
use tracing::warn;

use super::{
    Gateway, GatewayError, QUEUE_LEASED_KIND, QUEUE_PENDING_KIND, WORKER_TASK_KIND, pending_key,
};

/// Durable identity of work admitted for one chain worker step.
pub(crate) struct ChainWorkerTaskIdentity<'a> {
    pub(crate) namespace: &'a str,
    pub(crate) tenant: &'a str,
    pub(crate) chain_id: &'a str,
    pub(crate) step_index: usize,
    pub(crate) step_name: &'a str,
    pub(crate) queue: &'a str,
    pub(crate) action_type: &'a str,
    pub(crate) admitted_after: chrono::DateTime<chrono::Utc>,
}

impl Gateway {
    /// Find the one task that was admitted for a chain step after the supplied
    /// chain revision. A worker task is written before the chain can persist
    /// its `WaitingWorker` state, so an interrupted admission must adopt the
    /// durable task instead of generating another task ID on retry.
    ///
    /// The chain lock serializes new admissions. More than one matching task
    /// therefore represents legacy/interrupted ambiguity; fail closed rather
    /// than guessing which external worker delivery belongs to this step.
    pub(crate) async fn find_worker_task_for_chain_step(
        &self,
        identity: &ChainWorkerTaskIdentity<'_>,
    ) -> Result<Option<acteon_core::WorkerTask>, GatewayError> {
        let mut found = None;
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;
        while data_pages < 10 && migration_hops < 256 {
            let page = self
                .state
                .scan_keys_page_bounded(
                    identity.namespace,
                    identity.tenant,
                    KeyKind::Custom(WORKER_TASK_KIND.into()),
                    None,
                    cursor.as_deref(),
                    100,
                )
                .await?;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
            }
            for (key, raw) in page.entries {
                let Some(task_id) = key.rsplit(':').next() else {
                    continue;
                };
                let task = match self.decode_worker_task(
                    &raw,
                    identity.namespace,
                    identity.tenant,
                    task_id,
                ) {
                    Ok(task) => task,
                    Err(error) => {
                        warn!(%error, %task_id, "invalid worker record retained during chain admission lookup");
                        return Err(error);
                    }
                };
                let matches_step = task.chain_id.as_deref() == Some(identity.chain_id)
                    && task.step_index == Some(identity.step_index)
                    && task.step_name.as_deref() == Some(identity.step_name)
                    && task.queue == identity.queue
                    && task.action_type == identity.action_type
                    && task.created_at >= identity.admitted_after;
                if !matches_step {
                    continue;
                }
                if found.replace(task).is_some() {
                    return Err(GatewayError::TaskQueue(format!(
                        "multiple worker tasks found for chain `{}` step `{}`",
                        identity.chain_id, identity.step_name
                    )));
                }
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(found),
            }
        }
        Err(GatewayError::TaskQueue(format!(
            "bounded worker-task lookup budget exceeded for chain `{}` step `{}`",
            identity.chain_id, identity.step_name
        )))
    }

    /// Idempotently publish a continuation whose identity is already stored in
    /// its receiving workflow. A lost create acknowledgement must not reset it.
    pub(crate) async fn ensure_worker_task(
        &self,
        expected: acteon_core::WorkerTask,
    ) -> Result<(), GatewayError> {
        self.verify_worker_workflow_context(&expected).await?;
        if self
            .get_worker_task(&expected.namespace, &expected.tenant, &expected.task_id)
            .await?
            .is_none()
            && let Err(error) = self.enqueue_worker_task(expected.clone()).await
            && self
                .get_worker_task(&expected.namespace, &expected.tenant, &expected.task_id)
                .await?
                .is_none()
        {
            return Err(error);
        }
        let current = self
            .get_worker_task(&expected.namespace, &expected.tenant, &expected.task_id)
            .await?
            .ok_or_else(|| GatewayError::TaskQueue("continuation task disappeared".into()))?;
        if current.queue != expected.queue
            || current.action_type != expected.action_type
            || current.workflow_execution_id != expected.workflow_execution_id
            || current.chain_id != expected.chain_id
            || current.payload != expected.payload
            || current.execution_context != expected.execution_context
        {
            return Err(GatewayError::TaskQueue(
                "continuation task identity mismatch".into(),
            ));
        }
        if current.status.is_active() {
            self.state
                .set(
                    &pending_key(
                        &current.namespace,
                        &current.tenant,
                        &current.queue,
                        &current.task_id,
                    ),
                    "active",
                    None,
                )
                .await?;
        }
        Ok(())
    }

    /// Reconcile queue indexes across scopes. Active records remain discoverable
    /// through leases and retries; terminal and orphaned hints are removed.
    /// Returns the number of active records successfully reindexed. Invalid or
    /// unreadable records are retained and logged. Independent records are still
    /// attempted when a write fails. Discovery/pruning errors are returned;
    /// terminal cleanup is best-effort and logs failures for the next sweep.
    ///
    /// Explicit whole-store maintenance facade. Background cleanup calls the
    /// same scoped operations through bounded pages instead.
    pub async fn reconcile_worker_task_indexes(&self) -> Result<usize, GatewayError> {
        let rows = self
            .state
            .scan_keys_by_kind(KeyKind::Custom(WORKER_TASK_KIND.into()))
            .await?;
        let mut indexed = 0;
        let mut first_error = None;
        for (key, _) in rows {
            match self.repair_worker_task_indexes_key(&key).await {
                Ok(done) => indexed += usize::from(done),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        // Legacy leased hints are retained for active rows until settlement;
        // they never determine delivery or expiry in the new poll path.
        for kind in [QUEUE_PENDING_KIND, QUEUE_LEASED_KIND] {
            if let Err(error) = self.prune_worker_index(kind).await {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(indexed),
        }
    }

    pub(crate) async fn repair_worker_task_indexes_key(
        &self,
        canonical: &str,
    ) -> Result<bool, GatewayError> {
        let parts: Vec<_> = canonical.splitn(4, ':').collect();
        if parts.len() != 4 || parts[2] != WORKER_TASK_KIND {
            return Ok(false);
        }
        let Some(raw) = self
            .state
            .get(&super::task_key(parts[0], parts[1], parts[3]))
            .await?
        else {
            return Ok(false);
        };
        let task = match self.decode_worker_task(&raw, parts[0], parts[1], parts[3]) {
            Ok(task) => task,
            Err(error) => {
                warn!(%error, task_id = parts[3], "invalid queue record; retained for repair");
                return Ok(false);
            }
        };
        if task.status.is_active() {
            self.state
                .set(
                    &pending_key(&task.namespace, &task.tenant, &task.queue, &task.task_id),
                    "active",
                    None,
                )
                .await?;
            Ok(true)
        } else {
            self.remove_worker_indexes(&task).await;
            Ok(false)
        }
    }

    async fn prune_worker_index(&self, kind: &str) -> Result<(), GatewayError> {
        let rows = self
            .state
            .scan_keys_by_kind(KeyKind::Custom(kind.into()))
            .await?;
        let mut first_error = None;
        for (canonical, _) in rows {
            if let Err(error) = self.prune_worker_index_key(kind, &canonical).await {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(crate) async fn prune_worker_index_key(
        &self,
        kind: &str,
        canonical: &str,
    ) -> Result<(), GatewayError> {
        let parts: Vec<_> = canonical.splitn(5, ':').collect();
        if parts.len() != 5 || parts[2] != kind {
            return Ok(());
        }
        let task = match self.get_worker_task(parts[0], parts[1], parts[4]).await {
            Ok(task) => task,
            Err(error) => {
                warn!(%error, task_id = parts[4], "queue index cannot be validated; retained for repair");
                return if matches!(error, GatewayError::State(_)) {
                    Err(error)
                } else {
                    Ok(())
                };
            }
        };
        if task.is_some_and(|task| task.status.is_active() && task.queue == parts[3]) {
            return Ok(());
        }
        let key = StateKey::new(
            parts[0],
            parts[1],
            KeyKind::Custom(kind.into()),
            format!("{}:{}", parts[3], parts[4]),
        );
        self.state.delete(&key).await?;
        Ok(())
    }
}
