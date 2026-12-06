use super::*;

impl Gateway {
    /// Persist the definition an execution pins at start. Write-once per
    /// `{name}@{version}`: definitions are immutable per version, so a
    /// concurrent start of the same version is a no-op.
    ///
    /// Pinned definitions are never expired: an execution may sleep for
    /// months and must still resolve the version it started with.
    pub(crate) async fn pin_chain_definition(
        &self,
        namespace: &str,
        tenant: &str,
        config: &acteon_core::ChainConfig,
    ) -> Result<(), GatewayError> {
        let key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
            format!("{}@{}", config.name, config.version),
        );
        let json = serde_json::to_string(config).map_err(|e| {
            GatewayError::ChainError(format!("failed to serialize chain definition: {e}"))
        })?;
        let stored = self.encrypt_state_value(&json)?;
        self.state.check_and_set(&key, &stored, None).await?;
        Ok(())
    }

    /// Garbage-collect pinned chain definitions that nothing can resolve
    /// anymore. Returns the number of entries deleted.
    ///
    /// A pinned `{name}@{version}` entry is deleted only when **both** hold:
    ///
    /// - no chain state (active, or terminal but not yet expired) in that
    ///   namespace/tenant still references `(name, version)` — terminal
    ///   states keep resolving their definition for detail/history
    ///   endpoints until their TTL reaps them, so they count as references;
    /// - the version is older than `current - 1` for the registry's
    ///   definition of that name. New executions always pin the *current*
    ///   registry version, so keeping the latest version closes the
    ///   pin-then-persist window (a pin written mid-GC is never a delete
    ///   candidate); keeping `current - 1` additionally covers an execution
    ///   that read the definition just before an update and persists its
    ///   first state just after the reference scan.
    ///
    /// Conservative on read failures: if any chain state cannot be
    /// decrypted or parsed, the cycle aborts without deleting anything —
    /// that record might be the only reference to a candidate.
    pub async fn gc_pinned_definitions(&self) -> Result<usize, GatewayError> {
        let pinned = self
            .state
            .scan_keys_by_kind(KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()))
            .await?;
        if pinned.is_empty() {
            return Ok(0);
        }

        // Read the registry versions BEFORE the reference scan: a version
        // that becomes non-current during the scan stays protected for
        // this cycle and is reconsidered on the next one.
        let current_versions: HashMap<String, u64> = self.chain_domain.current_versions();

        // Reference set: every (namespace, tenant, name, version) some
        // chain state still resolves.
        let mut referenced: std::collections::HashSet<(String, String, String, u64)> =
            std::collections::HashSet::new();
        for (key, raw) in self.state.scan_keys_by_kind(KeyKind::Chain).await? {
            // Canonical key: {namespace}:{tenant}:chain:{chain_id}
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let json = self.decrypt_state_value(&raw).map_err(|e| {
                GatewayError::ChainError(format!(
                    "pinned-definition GC aborted: failed to decrypt chain state {key}: {e}"
                ))
            })?;
            let value: serde_json::Value = serde_json::from_str(&json).map_err(|e| {
                GatewayError::ChainError(format!(
                    "pinned-definition GC aborted: failed to parse chain state {key}: {e}"
                ))
            })?;
            let Some(name) = value.get("chain_name").and_then(|v| v.as_str()) else {
                continue;
            };
            // Pre-versioning states deserialize with the version default.
            let version = value
                .get("chain_version")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1);
            referenced.insert((
                parts[0].to_owned(),
                parts[1].to_owned(),
                name.to_owned(),
                version,
            ));
        }

        let mut deleted = 0usize;
        for (key, _) in pinned {
            // Canonical key: {namespace}:{tenant}:chain_def_pinned:{name}@{version}
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let (namespace, tenant, id) = (parts[0], parts[1], parts[3]);
            // The version is numeric and names may contain `@`, so split on
            // the LAST `@`. Unparseable ids are kept (never delete what we
            // don't understand).
            let Some((name, version)) = id.rsplit_once('@') else {
                continue;
            };
            let Ok(version) = version.parse::<u64>() else {
                continue;
            };
            if let Some(&current) = current_versions.get(name)
                && version.saturating_add(1) >= current
            {
                continue; // current or current-1 (or ahead of the registry)
            }
            if referenced.contains(&(
                namespace.to_owned(),
                tenant.to_owned(),
                name.to_owned(),
                version,
            )) {
                continue;
            }
            let state_key = StateKey::new(
                namespace,
                tenant,
                KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
                id,
            );
            match self.state.delete(&state_key).await {
                Ok(_) => {
                    deleted += 1;
                    self.chain_domain.remove_pinned(&(
                        namespace.to_owned(),
                        tenant.to_owned(),
                        name.to_owned(),
                        version,
                    ));
                }
                Err(e) => {
                    warn!(key = %key, error = %e, "failed to delete unreferenced pinned definition");
                }
            }
        }
        if deleted > 0 {
            debug!(deleted, "pinned-definition GC removed unreferenced entries");
        }
        Ok(deleted)
    }

    /// Resolve the definition an execution runs against, in order:
    /// process-local cache → pinned-definition store → the legacy snapshot
    /// embedded in pre-store executions → the live registry (pre-pinning
    /// executions only).
    pub async fn execution_config(
        &self,
        chain_state: &ChainState,
    ) -> Result<Option<acteon_core::ChainConfig>, GatewayError> {
        // Legacy executions (created before the pinned store) carry the
        // snapshot inline; honor it verbatim.
        if let Some(snapshot) = chain_state.config_snapshot.as_deref() {
            return Ok(Some(snapshot.clone()));
        }

        let cache_key = (
            chain_state.namespace.clone(),
            chain_state.tenant.clone(),
            chain_state.chain_name.clone(),
            chain_state.chain_version,
        );
        if let Some(config) = self.chain_domain.pinned(&cache_key) {
            return Ok(Some((*config).clone()));
        }

        let key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
            format!("{}@{}", chain_state.chain_name, chain_state.chain_version),
        );
        if let Some(raw) = self.state.get(&key).await? {
            let json = self.decrypt_state_value(&raw)?;
            let config: acteon_core::ChainConfig = serde_json::from_str(&json).map_err(|e| {
                GatewayError::ChainError(format!(
                    "failed to deserialize pinned chain definition: {e}"
                ))
            })?;
            self.chain_domain.cache_pinned(
                cache_key,
                std::sync::Arc::new(config.clone()),
                PINNED_CONFIG_CACHE_CAP,
            );
            return Ok(Some(config));
        }

        // Pre-pinning executions (no snapshot, no store entry): fall back
        // to the live registry, matching their original behavior.
        Ok(self.chain_domain.get(&chain_state.chain_name))
    }

    /// Deliver an external signal to a chain execution.
    ///
    /// The signal is buffered durably; if the chain is currently paused on a
    /// `wait_for_signal` step for this signal it is woken immediately,
    /// otherwise the buffered signal is consumed when the chain reaches the
    /// wait step.
    pub async fn signal_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
        payload: serde_json::Value,
    ) -> Result<(), GatewayError> {
        if signal_name.is_empty() {
            return Err(GatewayError::ChainError(
                "signal name must not be empty".into(),
            ));
        }

        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let result = self
            .signal_chain_locked(namespace, tenant, chain_id, signal_name, payload)
            .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    async fn signal_chain_locked(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
        payload: serde_json::Value,
    ) -> Result<(), GatewayError> {
        let chain_state = self
            .get_chain_status(namespace, tenant, chain_id)
            .await?
            .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

        if !chain_state.status.is_active() {
            return Err(GatewayError::ChainError(format!(
                "chain is not active (status: {:?})",
                chain_state.status
            )));
        }

        // Buffer the signal durably (FIFO) so every delivery is consumed
        // even if the chain has not reached the wait step yet — a second
        // signal must never overwrite the first. Appends happen under the
        // chain lock, so read-modify-write is safe.
        let buffer_key = signal_buffer_key(namespace, tenant, chain_id, signal_name);
        let mut buffered = self.read_signal_buffer(&buffer_key).await?;
        buffered.push(payload.clone());
        let buffer_json = serde_json::to_string(&buffered).map_err(|e| {
            GatewayError::ChainError(format!("failed to serialize signal buffer: {e}"))
        })?;
        self.state
            .set(&buffer_key, &buffer_json, Some(SIGNAL_BUFFER_TTL))
            .await?;

        self.append_execution_history(
            namespace,
            tenant,
            chain_id,
            ExecutionEventType::SignalReceived {
                signal_name: signal_name.to_owned(),
                payload,
            },
            None,
        )
        .await;

        // Wake the chain only when it is paused waiting for this signal.
        // (Waking a timer wait would be a no-op re-index; waking a running
        // chain is unnecessary — the buffered signal is consumed when the
        // wait step is reached.)
        let waiting_for_this_signal = matches!(
            &chain_state.wait_state,
            Some(WaitState::Signal { signal_name: awaited, .. }) if awaited == signal_name
        ) && chain_state.status == ChainStatus::WaitingSignal;

        if waiting_for_this_signal {
            let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
            self.state
                .index_chain_ready(&pending_key, self.clock.now().timestamp_millis())
                .await?;
            debug!(chain_id, signal_name, "signal delivered; chain woken");
        } else {
            debug!(
                chain_id,
                signal_name, "signal buffered for later consumption"
            );
        }

        Ok(())
    }

    /// Read the FIFO signal buffer (oldest first). Tolerates the legacy
    /// single-payload format by wrapping it in a one-element buffer.
    async fn read_signal_buffer(
        &self,
        buffer_key: &StateKey,
    ) -> Result<Vec<serde_json::Value>, GatewayError> {
        match self.state.get(buffer_key).await? {
            Some(raw) => {
                let value: serde_json::Value =
                    serde_json::from_str(&raw).unwrap_or(serde_json::Value::String(raw));
                Ok(match value {
                    serde_json::Value::Array(items) => items,
                    single => vec![single],
                })
            }
            None => Ok(Vec::new()),
        }
    }

    /// Peek the oldest buffered signal without consuming it. The caller
    /// pops it with [`Gateway::pop_buffered_signal`] only after the chain
    /// state recording its consumption has been persisted, so a crash in
    /// between re-delivers the signal instead of losing it.
    pub(crate) async fn peek_buffered_signal(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
    ) -> Result<Option<serde_json::Value>, GatewayError> {
        let buffer_key = signal_buffer_key(namespace, tenant, chain_id, signal_name);
        Ok(self
            .read_signal_buffer(&buffer_key)
            .await?
            .into_iter()
            .next())
    }

    /// Remove the oldest buffered signal (after its consumption has been
    /// durably recorded). Best-effort: a failure leaves the signal for
    /// at-least-once re-delivery.
    pub(crate) async fn pop_buffered_signal(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
    ) {
        let buffer_key = signal_buffer_key(namespace, tenant, chain_id, signal_name);
        let Ok(mut buffered) = self.read_signal_buffer(&buffer_key).await else {
            return;
        };
        if buffered.is_empty() {
            return;
        }
        buffered.remove(0);
        if buffered.is_empty() {
            let _ = self.state.delete(&buffer_key).await;
        } else if let Ok(json) = serde_json::to_string(&buffered) {
            let _ = self
                .state
                .set(&buffer_key, &json, Some(SIGNAL_BUFFER_TTL))
                .await;
        }
    }

    /// Merge search attributes into an execution. Existing keys are
    /// overwritten; other keys are preserved.
    pub async fn upsert_search_attributes(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        attributes: HashMap<String, serde_json::Value>,
    ) -> Result<ChainState, GatewayError> {
        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let result: Result<ChainState, GatewayError> = async {
            let mut chain_state = self
                .get_chain_status(namespace, tenant, chain_id)
                .await?
                .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

            chain_state
                .search_attributes
                .extend(attributes.iter().map(|(k, v)| (k.clone(), v.clone())));
            chain_state.updated_at = self.clock.now();

            let ttl = if chain_state.status.is_active() {
                None
            } else {
                self.completed_chain_ttl
            };
            let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
            self.persist_chain_state(&chain_key, &mut chain_state, ttl)
                .await?;

            self.append_execution_history(
                namespace,
                tenant,
                chain_id,
                ExecutionEventType::SearchAttributesUpserted { attributes },
                None,
            )
            .await;

            Ok(chain_state)
        }
        .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// Reset a chain execution to re-run from an earlier step.
    ///
    /// Works on terminal executions (completed, failed, cancelled, timed
    /// out) and on paused ones — any in-flight wait is abandoned (a pending
    /// worker task is cancelled best-effort). Step results from the reset
    /// point onward are discarded; results of steps executed *before* the
    /// target step on the recorded execution path are preserved, so
    /// `{{steps.NAME.*}}` templates keep resolving.
    ///
    /// The target step must exist in the execution's pinned definition and
    /// must have been reached by the original run.
    #[allow(clippy::too_many_lines)]
    pub async fn reset_execution(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        target_step: &str,
        reason: Option<String>,
    ) -> Result<ChainState, GatewayError> {
        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let result: Result<ChainState, GatewayError> = async {
            let mut chain_state = self
                .get_chain_status(namespace, tenant, chain_id)
                .await?
                .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

            let chain_config = self.execution_config(&chain_state).await?.ok_or_else(|| {
                GatewayError::ChainError(format!(
                    "chain configuration not found: {}",
                    chain_state.chain_name
                ))
            })?;

            let target_idx = chain_config
                .steps
                .iter()
                .position(|s| s.name == target_step)
                .ok_or_else(|| {
                    GatewayError::ChainError(format!(
                        "step `{target_step}` not found in chain `{}`",
                        chain_state.chain_name
                    ))
                })?;

            // The path records every visited step (linear and branched), so
            // membership is the single correct reached-check; an index
            // comparison would wrongly admit branch-skipped steps and leave
            // stale post-reset results behind.
            let reached = chain_state.execution_path.iter().any(|n| n == target_step);
            if !reached {
                return Err(GatewayError::ChainError(format!(
                    "cannot reset to step `{target_step}`: the execution never reached it"
                )));
            }

            // Abandon any in-flight wait. A pending worker task is cancelled
            // so a late completion can't race the reset (the resume hook
            // also checks the wait state, so this is belt-and-braces).
            if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
                let task_id = task_id.clone();
                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
            }
            chain_state.wait_state = None;

            // Keep only the part of the execution path strictly before the
            // first occurrence of the target step; results of those steps
            // are preserved, everything else is cleared for re-execution.
            let cut = chain_state
                .execution_path
                .iter()
                .position(|n| n == target_step)
                .unwrap_or(chain_state.execution_path.len());
            chain_state.execution_path.truncate(cut);
            let kept: std::collections::HashSet<&str> = chain_state
                .execution_path
                .iter()
                .map(String::as_str)
                .collect();
            for (i, step) in chain_config.steps.iter().enumerate() {
                if kept.contains(step.name.as_str()) {
                    continue;
                }
                if let Some(slot) = chain_state.step_results.get_mut(i) {
                    *slot = None;
                }
                if let Some(attempts) = chain_state.step_attempts.get_mut(i) {
                    *attempts = 0;
                }
                if let Some(history) = chain_state.step_history.get_mut(i) {
                    history.clear();
                }
            }

            let now = self.clock.now();
            chain_state.execution_path.push(target_step.to_owned());
            chain_state.current_step = target_idx;
            chain_state.status = ChainStatus::Running;
            chain_state.terminal_outcome = None;
            chain_state.cancel_reason = None;
            chain_state.cancelled_by = None;
            chain_state.updated_at = now;
            // An already-expired deadline would immediately time the
            // execution out again; restart the timeout window instead.
            #[allow(clippy::cast_possible_wrap)]
            if let (Some(expires_at), Some(timeout)) =
                (chain_state.expires_at, chain_config.timeout_seconds)
                && expires_at <= now
            {
                chain_state.expires_at = Some(now + chrono::Duration::seconds(timeout as i64));
            }

            let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
            self.persist_chain_state(&chain_key, &mut chain_state, None)
                .await?;

            // Terminal executions were removed from the pending index;
            // re-register so the background advancer drives the re-run.
            let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
            let pending_val = serde_json::json!({
                "chain_id": chain_id,
                "chain_name": chain_state.chain_name,
                "started_at": chain_state.started_at.to_rfc3339(),
            });
            self.state
                .set(&pending_key, &pending_val.to_string(), None)
                .await?;
            // Honor the target step's configured delay, as a normal
            // advancement would.
            #[allow(clippy::cast_possible_wrap)]
            let ready_at = chain_config.steps[target_idx]
                .delay_seconds
                .map_or(now.timestamp_millis(), |d| {
                    now.timestamp_millis() + (d as i64) * 1000
                });
            self.state.index_chain_ready(&pending_key, ready_at).await?;

            self.append_execution_history(
                namespace,
                tenant,
                chain_id,
                ExecutionEventType::ExecutionReset {
                    step_name: target_step.to_owned(),
                    step_index: target_idx,
                    reason,
                },
                None,
            )
            .await;

            debug!(
                chain_id,
                target_step, target_idx, "execution reset; re-running from step"
            );
            Ok(chain_state)
        }
        .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// List chain executions for visibility queries, including terminal
    /// executions (unlike [`Gateway::list_chains`], which only scans the
    /// pending index). This compatibility adapter returns one bounded page;
    /// callers that need to continue should use [`Self::list_executions_page`].
    pub async fn list_executions(
        &self,
        namespace: &str,
        tenant: &str,
        filter: &ExecutionFilter,
    ) -> Result<Vec<ChainState>, GatewayError> {
        Ok(self
            .list_executions_page(namespace, tenant, filter)
            .await?
            .executions)
    }

    /// Query the durable newest-first projection with fixed storage and memory
    /// bounds. Selective filters may return fewer than `limit`; `next_cursor`
    /// continues from the exact backend page boundary.
    pub async fn list_executions_page(
        &self,
        namespace: &str,
        tenant: &str,
        filter: &ExecutionFilter,
    ) -> Result<ExecutionPage, GatewayError> {
        let limit = filter
            .limit
            .unwrap_or(MAX_EXECUTION_QUERY_LIMIT)
            .clamp(1, MAX_EXECUTION_QUERY_LIMIT);
        let mut executions = Vec::new();
        let mut cursor = filter.cursor.clone();
        let mut examined = 0usize;
        loop {
            if executions.len() >= limit || examined >= MAX_EXECUTION_QUERY_EXAMINED {
                break;
            }
            let storage_limit = (limit - executions.len())
                .min(100)
                .min(MAX_EXECUTION_QUERY_EXAMINED - examined);
            let page = self
                .state
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    KeyKind::Custom(EXECUTION_LISTING_KIND.into()),
                    None,
                    cursor.as_deref(),
                    storage_limit,
                )
                .await?;
            examined = examined.saturating_add(page.examined);
            cursor = page.next_cursor;
            for (_, execution_id) in page.entries {
                let key = StateKey::new(namespace, tenant, KeyKind::Chain, execution_id);
                let Some(raw) = self.state.get(&key).await? else {
                    continue;
                };
                let Ok(json) = self.decrypt_state_value(&raw) else {
                    continue;
                };
                let Ok(state) = serde_json::from_str::<ChainState>(&json) else {
                    continue;
                };
                if state.namespace != namespace || state.tenant != tenant {
                    continue;
                }
                if let Some(ref name) = filter.chain_name
                    && &state.chain_name != name
                {
                    continue;
                }
                if let Some(ref status) = filter.status
                    && &state.status != status
                {
                    continue;
                }
                if let Some(after) = filter.started_after
                    && state.started_at < after
                {
                    continue;
                }
                if let Some(before) = filter.started_before
                    && state.started_at > before
                {
                    continue;
                }
                let attrs_match = filter.attributes.iter().all(|(key, expected)| {
                    state
                        .search_attributes
                        .get(key)
                        .is_some_and(|value| match value {
                            serde_json::Value::String(value) => value == expected,
                            other => &other.to_string() == expected,
                        })
                });
                if attrs_match {
                    executions.push(state);
                }
            }
            if cursor.is_none() {
                break;
            }
        }
        Ok(ExecutionPage {
            executions,
            next_cursor: cursor,
            examined,
        })
    }
}
