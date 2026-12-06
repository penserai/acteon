use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, Utc};

use acteon_core::{
    DlqFailureKind, MAX_DLQ_ERROR_BYTES, MAX_DLQ_EVENT_BYTES, PushDeliveryDlqEntry,
    TaskPushNotificationConfig,
};
use acteon_state::CasResult;

use super::records::{
    DurableTaskCallback, DurableTaskDeliveryLease, DurableTaskRecord, PushDeadLetterResolution,
    TaskPushDeliveryClaim, push_config_digest,
};
use super::{
    MAX_CAS_RETRY_ATTEMPTS, MAX_DURABLE_TASK_CALLBACKS, MAX_DURABLE_TASK_DEAD_LETTERS,
    MAX_TASK_PUSH_LEASE, TaskEngine, TaskEngineError, TaskScope,
};

impl TaskEngine {
    /// Upsert one callback configuration inside the Task envelope. A new
    /// callback starts at the current delivery tail; updating one preserves
    /// its delivery state and original creation timestamp. An actively leased
    /// callback cannot change underneath the request already in flight.
    pub async fn upsert_push_config(
        &self,
        scope: &TaskScope,
        task_id: &str,
        mut config: TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, TaskEngineError> {
        Self::validate_push_config_identity(scope, task_id, &config)?;
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let legacy_row_exists = self
            .state
            .get(&scope.legacy_push_config_key(task_id, &config.id))
            .await?
            .is_some();
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let existed = record.delivery.callbacks.contains_key(&config.id);
            if !existed && record.delivery.callbacks.len() >= MAX_DURABLE_TASK_CALLBACKS {
                return Err(TaskEngineError::PushConfigCapacityExceeded);
            }
            let callback = match record.delivery.callbacks.get(&config.id) {
                Some(existing) => {
                    if existing.lease.is_some() {
                        return Err(TaskEngineError::PushConfigDeliveryInFlight);
                    }
                    config.created_at = existing.config.created_at;
                    let mut updated = existing.clone();
                    updated.config = config.clone();
                    updated
                }
                None => DurableTaskCallback::new(config.clone(), record.delivery.next_sequence),
            };
            if config.updated_at < config.created_at {
                return Err(TaskEngineError::PushConfigIdentityMismatch);
            }
            record
                .delivery
                .callbacks
                .insert(config.id.clone(), callback);
            let imported = record
                .delivery
                .legacy_config_imports
                .remove(&config.id)
                .is_some();
            if legacy_row_exists
                || imported
                || record
                    .delivery
                    .legacy_config_native_overrides
                    .contains(&config.id)
            {
                record
                    .delivery
                    .legacy_config_native_overrides
                    .insert(config.id.clone());
            }
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    let operation = if existed { "update" } else { "create" };
                    self.emit_push_config_audit(&record.task, operation, &config.id)
                        .await;
                    return Ok(config);
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Read one callback configuration without exposing cursor or delivery
    /// state.
    pub async fn get_push_config(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
    ) -> Result<Option<TaskPushNotificationConfig>, TaskEngineError> {
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let key = scope.task_key(task_id);
        let Some(raw) = self.state.get(&key).await? else {
            return Err(TaskEngineError::NotFound(task_id.into()));
        };
        let record = DurableTaskRecord::decode(&raw)?;
        Ok(record
            .delivery
            .callbacks
            .get(config_id)
            .map(|callback| callback.config.clone()))
    }

    /// List callback configurations in stable ID order.
    pub async fn list_push_configs(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<Vec<TaskPushNotificationConfig>, TaskEngineError> {
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let key = scope.task_key(task_id);
        let Some(raw) = self.state.get(&key).await? else {
            return Err(TaskEngineError::NotFound(task_id.into()));
        };
        let record = DurableTaskRecord::decode(&raw)?;
        Ok(record
            .delivery
            .callbacks
            .values()
            .map(|callback| callback.config.clone())
            .collect())
    }

    /// Claim one callback's next unacknowledged event under a fenced lease.
    /// Concurrent replicas race through the Task CAS; at most one receives a
    /// claim for a given callback and sequence.
    pub async fn claim_push_delivery(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
        worker_id: &str,
        lease_for: Duration,
    ) -> Result<Option<TaskPushDeliveryClaim>, TaskEngineError> {
        if worker_id.is_empty() || worker_id.len() > 256 {
            return Err(TaskEngineError::InvalidPushWorkerId);
        }
        if lease_for.is_zero() || lease_for > MAX_TASK_PUSH_LEASE {
            return Err(TaskEngineError::InvalidPushLeaseDuration);
        }
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let lease_delta = chrono::Duration::from_std(lease_for)
            .map_err(|_| TaskEngineError::InvalidPushLeaseDuration)?;
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let now = self.clock.now();
            let callback = record
                .delivery
                .callbacks
                .get(config_id)
                .ok_or_else(|| TaskEngineError::PushConfigNotFound(config_id.into()))?;
            if callback.blocked
                || callback.next_attempt_at.is_some_and(|ready| ready > now)
                || callback
                    .lease
                    .as_ref()
                    .is_some_and(|lease| lease.expires_at > now)
            {
                return Ok(None);
            }
            let sequence = callback
                .acknowledged_sequence
                .checked_add(1)
                .ok_or(TaskEngineError::PushDeliverySequenceExhausted)?;
            let Some(event) = record
                .delivery
                .events
                .iter()
                .find(|event| event.sequence == sequence)
                .cloned()
            else {
                return Ok(None);
            };
            let attempt = callback
                .attempts
                .checked_add(1)
                .ok_or(TaskEngineError::PushDeliveryAttemptExhausted)?;
            let lease = DurableTaskDeliveryLease {
                lease_id: uuid::Uuid::now_v7().to_string(),
                worker_id: worker_id.into(),
                sequence,
                event_id: event.event_id.clone(),
                attempt,
                claimed_at: now,
                expires_at: now + lease_delta,
            };
            let config = {
                let callback = record
                    .delivery
                    .callbacks
                    .get_mut(config_id)
                    .expect("callback remained present inside one record");
                callback.attempts = attempt;
                callback.next_attempt_at = None;
                callback.lease = Some(lease.clone());
                callback.config.clone()
            };
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    return Ok(Some(TaskPushDeliveryClaim {
                        task_id: task_id.into(),
                        config,
                        sequence,
                        event_id: event.event_id,
                        occurred_at: event.occurred_at,
                        payload: event.payload,
                        attempt,
                        lease_id: lease.lease_id,
                        lease_expires_at: lease.expires_at,
                    }));
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Acknowledge a successful leased delivery and advance exactly one
    /// sequence. A stale or replaced owner cannot advance the cursor.
    pub async fn acknowledge_push_delivery(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
        lease_id: &str,
    ) -> Result<(), TaskEngineError> {
        self.finish_push_delivery(scope, task_id, config_id, lease_id, None)
            .await
    }

    /// Release a failed claim and durably schedule its same sequence for a
    /// later attempt.
    pub async fn retry_push_delivery_at(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
        lease_id: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<(), TaskEngineError> {
        self.finish_push_delivery(scope, task_id, config_id, lease_id, Some(retry_at))
            .await
    }

    async fn finish_push_delivery(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
        lease_id: &str,
        retry_at: Option<DateTime<Utc>>,
    ) -> Result<(), TaskEngineError> {
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let callback = record
                .delivery
                .callbacks
                .get_mut(config_id)
                .ok_or_else(|| TaskEngineError::PushConfigNotFound(config_id.into()))?;
            let lease = callback
                .lease
                .as_ref()
                .filter(|lease| lease.lease_id == lease_id)
                .cloned()
                .ok_or(TaskEngineError::PushDeliveryLeaseLost)?;
            if lease.expires_at <= self.clock.now() {
                return Err(TaskEngineError::PushDeliveryLeaseLost);
            }
            callback.lease = None;
            if let Some(retry_at) = retry_at {
                if retry_at < self.clock.now() {
                    return Err(TaskEngineError::InvalidPushRetryTime);
                }
                callback.next_attempt_at = Some(retry_at);
            } else {
                callback.acknowledged_sequence = lease.sequence;
                callback.next_attempt_at = None;
                callback.attempts = 0;
                record.delivery.prune_acknowledged();
            }
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    return Ok(());
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Move a terminally failed leased event into the Task envelope's bounded
    /// dead-letter state. The callback remains blocked at this sequence until
    /// an operator policy resolves it.
    pub async fn dead_letter_push_delivery(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
        lease_id: &str,
        failure_kind: DlqFailureKind,
        last_error: &str,
    ) -> Result<PushDeliveryDlqEntry, TaskEngineError> {
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            if record.delivery.dead_letters.len() >= MAX_DURABLE_TASK_DEAD_LETTERS {
                return Err(TaskEngineError::PushDeadLetterCapacityExceeded);
            }
            let callback = record
                .delivery
                .callbacks
                .get(config_id)
                .ok_or_else(|| TaskEngineError::PushConfigNotFound(config_id.into()))?;
            let lease = callback
                .lease
                .as_ref()
                .filter(|lease| lease.lease_id == lease_id)
                .cloned()
                .ok_or(TaskEngineError::PushDeliveryLeaseLost)?;
            let now = self.clock.now();
            if lease.expires_at <= now {
                return Err(TaskEngineError::PushDeliveryLeaseLost);
            }
            let event = record
                .delivery
                .events
                .iter()
                .find(|event| event.sequence == lease.sequence)
                .ok_or_else(|| {
                    TaskEngineError::InvalidDurableRecord("leased event is absent".into())
                })?;
            let entry = PushDeliveryDlqEntry::new_at(
                uuid::Uuid::now_v7().to_string(),
                config_id,
                task_id,
                &scope.namespace,
                &scope.tenant,
                &callback.config.url,
                failure_kind,
                last_error,
                callback.attempts,
                serde_json::to_string(&event.payload)?,
                now,
            )
            .with_delivery_identity(lease.sequence, &lease.event_id);
            let callback = record
                .delivery
                .callbacks
                .get_mut(config_id)
                .expect("callback remained present inside one record");
            callback.lease = None;
            callback.next_attempt_at = None;
            callback.blocked = true;
            record.delivery.dead_letters.push(entry.clone());
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    return Ok(entry);
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Project Task-embedded dead letters without exposing callback lease state.
    pub async fn list_push_dead_letters(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<Vec<PushDeliveryDlqEntry>, TaskEngineError> {
        let key = scope.task_key(task_id);
        let Some(raw) = self.state.get(&key).await? else {
            return Err(TaskEngineError::NotFound(task_id.into()));
        };
        Ok(DurableTaskRecord::decode(&raw)?.delivery.dead_letters)
    }

    /// Import append-only dead letters written by a pre-envelope worker.
    ///
    /// The Task envelope wins an exact ID replay. A duplicate ID with different
    /// evidence is rejected rather than hidden, and the capacity check covers
    /// the merged set before the Task CAS commits. Callers may delete standalone
    /// rows only after this method succeeds.
    pub async fn import_legacy_push_dead_letters(
        &self,
        scope: &TaskScope,
        task_id: &str,
        entries: Vec<PushDeliveryDlqEntry>,
    ) -> Result<usize, TaskEngineError> {
        let mut incoming_ids = HashSet::with_capacity(entries.len());
        for entry in &entries {
            if entry.task_id != task_id
                || entry.namespace != scope.namespace
                || entry.tenant != scope.tenant
                || entry.sequence.is_some()
                || entry.event_id.is_some()
                || uuid::Uuid::parse_str(&entry.id).is_err()
                || entry.config_id.is_empty()
                || entry.url.is_empty()
                || entry.attempts == 0
                || entry.first_failed_at > entry.last_failed_at
                || entry.last_error.len() > MAX_DLQ_ERROR_BYTES
                || entry.event_json.len() > MAX_DLQ_EVENT_BYTES
                || !incoming_ids.insert(entry.id.as_str())
            {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "invalid legacy callback dead letter".into(),
                ));
            }
        }
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let mut imported = 0usize;
            for entry in &entries {
                if let Some(existing) = record
                    .delivery
                    .dead_letters
                    .iter()
                    .find(|existing| existing.id == entry.id)
                {
                    if existing != entry {
                        return Err(TaskEngineError::InvalidDurableRecord(
                            "legacy callback dead-letter ID conflicts with Task evidence".into(),
                        ));
                    }
                    continue;
                }
                record.delivery.dead_letters.push(entry.clone());
                imported += 1;
            }
            if imported == 0 {
                return Ok(0);
            }
            if record.delivery.dead_letters.len() > MAX_DURABLE_TASK_DEAD_LETTERS {
                return Err(TaskEngineError::PushDeadLetterCapacityExceeded);
            }
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => return Ok(imported),
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Resolve one Task-embedded dead letter under the same CAS as its callback
    /// cursor. Retrying keeps the failed sequence pending; discarding advances
    /// over that sequence. Both operations unblock the callback atomically.
    pub async fn resolve_push_dead_letter(
        &self,
        scope: &TaskScope,
        task_id: &str,
        entry_id: &str,
        resolution: PushDeadLetterResolution,
    ) -> Result<PushDeliveryDlqEntry, TaskEngineError> {
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let index = record
                .delivery
                .dead_letters
                .iter()
                .position(|entry| entry.id == entry_id)
                .ok_or_else(|| TaskEngineError::PushDeadLetterNotFound(entry_id.into()))?;
            let entry = record.delivery.dead_letters[index].clone();
            if let Some(callback) = record.delivery.callbacks.get_mut(&entry.config_id)
                && callback.blocked
                && callback.lease.is_none()
                && entry.sequence == callback.acknowledged_sequence.checked_add(1)
            {
                if resolution == PushDeadLetterResolution::Discard {
                    callback.acknowledged_sequence = callback
                        .acknowledged_sequence
                        .checked_add(1)
                        .ok_or(TaskEngineError::PushDeliverySequenceExhausted)?;
                }
                callback.attempts = 0;
                callback.next_attempt_at = None;
                callback.blocked = false;
            }
            record.delivery.dead_letters.remove(index);
            record.delivery.prune_acknowledged();
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    return Ok(entry);
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Whether the one-time standalone push-config scan has been committed for
    /// this Task. Callers use this before scanning the legacy key kind.
    pub async fn push_config_migration_complete(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<bool, TaskEngineError> {
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let key = scope.task_key(task_id);
        let Some(raw) = self.state.get(&key).await? else {
            return Err(TaskEngineError::NotFound(task_id.into()));
        };
        Ok(DurableTaskRecord::decode(&raw)?
            .delivery
            .legacy_config_scan_complete)
    }

    /// Import legacy standalone configurations once and seal the migration
    /// marker in the same Task CAS. Existing envelope entries win a race with a
    /// stale legacy row; newly imported callbacks start at the current tail.
    pub async fn import_legacy_push_configs(
        &self,
        scope: &TaskScope,
        task_id: &str,
        configs: Vec<TaskPushNotificationConfig>,
    ) -> Result<Vec<TaskPushNotificationConfig>, TaskEngineError> {
        for config in &configs {
            Self::validate_push_config_identity(scope, task_id, config)?;
        }
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            if !record.delivery.legacy_config_scan_complete {
                let tail = record.delivery.next_sequence;
                let mut imported_ids = Vec::new();
                for config in &configs {
                    let digest = push_config_digest(config)?;
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        record.delivery.callbacks.entry(config.id.clone())
                    {
                        imported_ids.push(config.id.clone());
                        entry.insert(DurableTaskCallback::new(config.clone(), tail));
                        record
                            .delivery
                            .legacy_config_imports
                            .insert(config.id.clone(), digest);
                    }
                }
                if record.delivery.callbacks.len() > MAX_DURABLE_TASK_CALLBACKS {
                    return Err(TaskEngineError::PushConfigCapacityExceeded);
                }
                record.delivery.legacy_config_scan_complete = true;
                record.delivery.validate(&record.task)?;
                let payload = record.encode()?;
                if matches!(
                    self.state
                        .compare_and_swap(&key, version, &payload, None)
                        .await?,
                    CasResult::Conflict { .. }
                ) {
                    continue;
                }
                for config_id in imported_ids {
                    self.emit_push_config_audit(&record.task, "legacy_import", &config_id)
                        .await;
                }
            }
            return Ok(record
                .delivery
                .callbacks
                .values()
                .map(|callback| callback.config.clone())
                .collect());
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Reconcile the complete standalone configuration snapshot after all
    /// pre-envelope writers have been stopped. Imported callbacks follow old
    /// creates, updates, and deletes; callbacks subsequently changed through
    /// native envelope CRUD remain authoritative. The successful Task CAS
    /// clears migration provenance, after which callers may delete standalone
    /// rows.
    pub async fn finalize_legacy_push_configs(
        &self,
        scope: &TaskScope,
        task_id: &str,
        configs: Vec<TaskPushNotificationConfig>,
    ) -> Result<Vec<TaskPushNotificationConfig>, TaskEngineError> {
        let mut snapshot = BTreeMap::new();
        for config in configs {
            Self::validate_push_config_identity(scope, task_id, &config)?;
            if snapshot.insert(config.id.clone(), config).is_some() {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "duplicate standalone callback configuration".into(),
                ));
            }
        }
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let tail = record.delivery.next_sequence;
            let tracked_ids = record
                .delivery
                .legacy_config_imports
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            let mut mutations = Vec::new();
            for id in tracked_ids {
                if let Some(config) = snapshot.get(&id) {
                    let callback = record.delivery.callbacks.get_mut(&id).ok_or_else(|| {
                        TaskEngineError::InvalidDurableRecord(
                            "legacy callback provenance lost its configuration".into(),
                        )
                    })?;
                    if callback.lease.is_some() {
                        return Err(TaskEngineError::PushConfigDeliveryInFlight);
                    }
                    if push_config_digest(&callback.config)? != push_config_digest(config)? {
                        callback.config = config.clone();
                        mutations.push(("legacy_cutover_update", id.clone()));
                    }
                } else {
                    let callback = record.delivery.callbacks.get(&id).ok_or_else(|| {
                        TaskEngineError::InvalidDurableRecord(
                            "legacy callback provenance lost its configuration".into(),
                        )
                    })?;
                    if callback.lease.is_some() {
                        return Err(TaskEngineError::PushConfigDeliveryInFlight);
                    }
                    record.delivery.callbacks.remove(&id);
                    mutations.push(("legacy_cutover_delete", id));
                }
            }
            for (id, config) in &snapshot {
                if record.delivery.legacy_config_native_overrides.contains(id) {
                    continue;
                }
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    record.delivery.callbacks.entry(id.clone())
                {
                    entry.insert(DurableTaskCallback::new(config.clone(), tail));
                    mutations.push(("legacy_cutover_import", id.clone()));
                }
            }
            if record.delivery.callbacks.len() > MAX_DURABLE_TASK_CALLBACKS {
                return Err(TaskEngineError::PushConfigCapacityExceeded);
            }
            record.delivery.legacy_config_scan_complete = true;
            record.delivery.legacy_config_imports.clear();
            record.delivery.legacy_config_native_overrides.clear();
            record.delivery.prune_acknowledged();
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    for (operation, config_id) in mutations {
                        self.emit_push_config_audit(&record.task, operation, &config_id)
                            .await;
                    }
                    return Ok(record
                        .delivery
                        .callbacks
                        .values()
                        .map(|callback| callback.config.clone())
                        .collect());
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }

    /// Delete a callback configuration and immediately release any event-log
    /// prefix retained only for that callback. Returns `false` when absent.
    pub async fn delete_push_config(
        &self,
        scope: &TaskScope,
        task_id: &str,
        config_id: &str,
    ) -> Result<bool, TaskEngineError> {
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        let legacy_row_exists = self
            .state
            .get(&scope.legacy_push_config_key(task_id, config_id))
            .await?
            .is_some();
        let key = scope.task_key(task_id);
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.into()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            if record.delivery.callbacks.remove(config_id).is_none() {
                return Ok(false);
            }
            let imported = record
                .delivery
                .legacy_config_imports
                .remove(config_id)
                .is_some();
            if legacy_row_exists
                || imported
                || record
                    .delivery
                    .legacy_config_native_overrides
                    .contains(config_id)
            {
                record
                    .delivery
                    .legacy_config_native_overrides
                    .insert(config_id.to_owned());
            }
            record.delivery.prune_acknowledged();
            record.delivery.validate(&record.task)?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    self.emit_push_config_audit(&record.task, "delete", config_id)
                        .await;
                    return Ok(true);
                }
                CasResult::Conflict { .. } => {}
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.into()))
    }
}
