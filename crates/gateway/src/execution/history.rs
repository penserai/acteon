use super::*;

impl Gateway {
    pub(crate) fn terminal_chain_history_event(
        chain_state: &ChainState,
        outcome: &str,
    ) -> Option<ExecutionEventType> {
        let last_error = || {
            chain_state
                .step_results
                .iter()
                .rev()
                .flatten()
                .find_map(|result| result.error.clone())
                .unwrap_or_else(|| "chain failed".to_owned())
        };
        match outcome {
            "chain_completed" => Some(ExecutionEventType::ExecutionCompleted),
            "chain_failed" | "chain_definition_changed" => {
                Some(ExecutionEventType::ExecutionFailed {
                    error: last_error(),
                })
            }
            "chain_cancelled" => Some(ExecutionEventType::ExecutionCancelled {
                reason: chain_state.cancel_reason.clone(),
            }),
            "chain_timed_out" => Some(ExecutionEventType::ExecutionTimedOut),
            _ => None,
        }
    }

    pub(crate) fn persisted_terminal_chain_outcome(chain_state: &ChainState) -> Option<&str> {
        match chain_state.status {
            ChainStatus::Completed => Some("chain_completed"),
            ChainStatus::Failed => Some(
                chain_state
                    .terminal_outcome
                    .as_deref()
                    .unwrap_or("chain_failed"),
            ),
            ChainStatus::Cancelled => Some("chain_cancelled"),
            ChainStatus::TimedOut => Some("chain_timed_out"),
            _ => None,
        }
    }

    /// Ensure the terminal history event for this durable chain revision is
    /// present. The receipt owns the allocated event ID and payload, allowing
    /// recovery to finish an interrupted append without allocating a duplicate.
    #[allow(clippy::too_many_lines, clippy::single_match_else)]
    pub(crate) async fn append_chain_terminal_history(
        &self,
        chain_state: &ChainState,
        event: ExecutionEventType,
        ttl: Option<Duration>,
    ) -> Result<bool, GatewayError> {
        let Some(current) = self
            .get_chain_status(
                &chain_state.namespace,
                &chain_state.tenant,
                &chain_state.chain_id,
            )
            .await?
        else {
            return Ok(false);
        };
        if current.status.is_active()
            || current.status != chain_state.status
            || current
                .history_retention
                .as_ref()
                .map(|marker| &marker.intent_id)
                != chain_state
                    .history_retention
                    .as_ref()
                    .map(|marker| &marker.intent_id)
            || current
                .history_retention
                .as_ref()
                .is_some_and(|marker| !marker.applied)
        {
            return Ok(false);
        }
        let chain_state = &current;
        let revision = chain_state.state_version.ok_or_else(|| {
            GatewayError::ChainError("terminal chain state has no version".to_owned())
        })?;
        let revision = chain_state
            .history_retention
            .as_ref()
            .map_or_else(|| revision.to_string(), |marker| marker.intent_id.clone());
        self.append_chain_history_once(
            chain_state,
            event,
            ttl,
            EXEC_HISTORY_TERMINAL_KIND,
            &revision,
            self.clock.now(),
        )
        .await
    }

    /// Receipt-backed start event for a prepared durable admission. The stable
    /// revision is one even when recovery discovers an already advanced chain.
    pub(crate) async fn append_admitted_chain_start_history(
        &self,
        state: &ChainState,
    ) -> Result<bool, GatewayError> {
        self.append_chain_history_once(
            state,
            ExecutionEventType::ExecutionStarted {
                name: state.chain_name.clone(),
                version: state.chain_version,
                input: state.origin_action.payload.clone(),
            },
            None,
            "exec_history_admission",
            "1",
            state.started_at,
        )
        .await
    }

    #[allow(clippy::too_many_lines, clippy::single_match_else)]
    async fn append_chain_history_once(
        &self,
        chain_state: &ChainState,
        event: ExecutionEventType,
        _ttl: Option<Duration>,
        receipt_kind: &str,
        revision: &str,
        event_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, GatewayError> {
        let receipt_key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::Custom(receipt_kind.into()),
            format!("{}:{revision}", chain_state.chain_id),
        );
        let receipt = match self.state.get(&receipt_key).await? {
            Some(raw) => {
                let json = self.decrypt_state_value(&raw)?;
                serde_json::from_str(&json).map_err(|error| {
                    GatewayError::ChainError(format!(
                        "failed to deserialize chain history receipt: {error}"
                    ))
                })?
            }
            None => {
                let counter_key = StateKey::new(
                    chain_state.namespace.as_str(),
                    chain_state.tenant.as_str(),
                    KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
                    &chain_state.chain_id,
                );
                let event_id = sequence::allocate(self.state.as_ref(), &counter_key).await?;
                let receipt = HistoryEventReceipt {
                    event: acteon_core::ExecutionEvent {
                        event_id,
                        timestamp: event_at,
                        event,
                    },
                };
                let json = serde_json::to_string(&receipt).map_err(|error| {
                    GatewayError::ChainError(format!(
                        "failed to serialize chain history receipt: {error}"
                    ))
                })?;
                let stored = self.encrypt_state_value(&json)?;
                if self
                    .state
                    .check_and_set(&receipt_key, &stored, None)
                    .await?
                {
                    receipt
                } else {
                    let raw = self.state.get(&receipt_key).await?.ok_or_else(|| {
                        GatewayError::ChainError(
                            "chain history receipt disappeared during append".to_owned(),
                        )
                    })?;
                    let json = self.decrypt_state_value(&raw)?;
                    serde_json::from_str(&json).map_err(|error| {
                        GatewayError::ChainError(format!(
                            "failed to deserialize chain history receipt: {error}"
                        ))
                    })?
                }
            }
        };
        let event_key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::Custom(EXEC_HISTORY_KIND.into()),
            format!("{}:{:08}", chain_state.chain_id, receipt.event.event_id),
        );
        let membership = chain_state
            .history_retention
            .as_ref()
            .filter(|marker| marker.applied)
            .map(|marker| {
                retention::EventRetention::new(
                    StateKey::new(
                        chain_state.namespace.as_str(),
                        chain_state.tenant.as_str(),
                        KeyKind::Chain,
                        &chain_state.chain_id,
                    ),
                    marker.intent_id.clone(),
                )
            });
        let stored_event = retention::StoredHistoryEvent {
            event: receipt.event.clone(),
            retention: membership,
        };
        let json = serde_json::to_string(&stored_event).map_err(|error| {
            GatewayError::ChainError(format!(
                "failed to serialize execution history event: {error}"
            ))
        })?;
        let stored = self.encrypt_state_value(&json)?;
        let appended = self.state.check_and_set(&event_key, &stored, None).await?;
        Ok(appended)
    }

    /// Append an event to an execution's history log. Best-effort: failures
    /// are logged but never propagate, so a history outage cannot fail the
    /// execution itself.
    ///
    /// Storage is append-only: each event lives under its own key
    /// (`{execution_id}:{seq:08}`) with the sequence allocated by an atomic
    /// counter, so sequence allocation is bounded independently of history length.
    /// The counter remains durable to prevent ID reuse by delayed operations.
    /// Appends without an explicit TTL join an applied native retention intent;
    /// reads hide them at its deadline while bounded cleanup reclaims them.
    /// An explicit TTL publishes or extends one stable intent for the execution;
    /// it never rewrites prior event rows. Receipt-owned history ignores it.
    /// Appends after known native owner expiry are dropped. Receipt-owned chain
    /// history ignores an explicit TTL. Scope lookup failures are best-effort
    /// drops, like sequence or storage failures.
    /// `ttl` remains an API compatibility parameter and now controls logical
    /// visibility plus bounded physical cleanup through that intent.
    pub async fn append_execution_history(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        event: ExecutionEventType,
        ttl: Option<Duration>,
    ) {
        let counter_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
            execution_id,
        );
        let event_id = match sequence::allocate(self.state.as_ref(), &counter_key).await {
            Ok(event_id) => event_id,
            Err(e) => {
                warn!(execution_id, error = %e, "failed to allocate history sequence; event dropped");
                return;
            }
        };

        if event_id > acteon_core::MAX_HISTORY_EVENTS as u64 && !event.is_terminal() {
            warn!(
                execution_id,
                "execution history at capacity; non-terminal event dropped"
            );
            return;
        }

        let scope = match Box::pin(self.history_append_scope(namespace, tenant, execution_id)).await
        {
            Ok(scope) => scope,
            Err(error) => {
                warn!(execution_id, %error, "failed to resolve history retention; event dropped");
                return;
            }
        };
        let membership = match scope {
            retention::AppendScope::Protected => None,
            retention::AppendScope::Gone => return,
            retention::AppendScope::Retained(membership) if ttl.is_none() => Some(membership),
            retention::AppendScope::Open | retention::AppendScope::Retained(_) => {
                if let Some(ttl) = ttl {
                    match retention::prepare_explicit(
                        self,
                        namespace,
                        tenant,
                        execution_id,
                        event_id,
                        ttl,
                    )
                    .await
                    {
                        Ok(membership) => Some(membership),
                        Err(error) => {
                            warn!(execution_id, %error, "failed to prepare explicit history retention; event dropped");
                            return;
                        }
                    }
                } else {
                    None
                }
            }
        };
        let entry = retention::StoredHistoryEvent {
            event: acteon_core::ExecutionEvent {
                event_id,
                timestamp: self.clock.now(),
                event,
            },
            retention: membership,
        };
        let json = match serde_json::to_string(&entry) {
            Ok(json) => json,
            Err(e) => {
                warn!(execution_id, error = %e, "failed to serialize execution history event");
                return;
            }
        };
        let stored = match self.encrypt_state_value(&json) {
            Ok(v) => v,
            Err(e) => {
                warn!(execution_id, error = %e, "failed to encrypt execution history event");
                return;
            }
        };
        let event_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(EXEC_HISTORY_KIND.into()),
            format!("{execution_id}:{event_id:08}"),
        );
        if let Err(e) = self.state.set(&event_key, &stored, None).await {
            warn!(execution_id, error = %e, "failed to persist execution history event");
        }
    }

    /// Load the history log for an execution (events ordered by sequence).
    /// Returns an empty history when none has been recorded.
    /// Events with internal retention membership and untagged rows within an
    /// explicit or native seal are hidden at the intent deadline. Older records
    /// written with backend TTL retain that behavior. This response still loads
    /// the whole log; intent deadlines are cached within the read.
    pub async fn get_execution_history(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
    ) -> Result<ExecutionHistory, GatewayError> {
        Ok(self
            .get_execution_history_page(
                namespace,
                tenant,
                execution_id,
                None,
                acteon_core::MAX_HISTORY_EVENTS + 1,
            )
            .await?
            .history)
    }

    /// Read a bounded history page. The continuation is the backend's opaque
    /// page-boundary token; restart may repeat the current traversal but cannot
    /// grant authority or create an execution effect.
    pub async fn get_execution_history_page(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        initial_cursor: Option<String>,
        requested_limit: usize,
    ) -> Result<ExecutionHistoryPage, GatewayError> {
        let hard_limit = acteon_core::MAX_HISTORY_EVENTS + 1;
        let limit = requested_limit.clamp(1, hard_limit);
        let explicit = retention::explicit_intent(self, namespace, tenant, execution_id).await?;
        let native = retention::native_intent(self, namespace, tenant, execution_id).await?;
        let explicit_expired = explicit
            .as_ref()
            .is_some_and(|intent| intent.expires_at <= self.clock.now());
        let native_expired = native
            .as_ref()
            .is_some_and(|intent| intent.expires_at <= self.clock.now());
        let mut events = Vec::with_capacity(limit);
        let mut retention_cache = HashMap::new();
        let mut cursor = initial_cursor;
        let mut examined = 0usize;
        loop {
            if events.len() >= limit || examined >= hard_limit {
                break;
            }
            let storage_limit = (limit - events.len()).min(256).min(hard_limit - examined);
            let page = self
                .state
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    KeyKind::Custom(EXEC_HISTORY_KIND.into()),
                    Some(&format!("{execution_id}:")),
                    cursor.as_deref(),
                    storage_limit,
                )
                .await?;
            examined = examined.saturating_add(page.examined);
            cursor = page.next_cursor;
            for (canonical, raw) in page.entries {
                let json = self.decrypt_state_value(&raw)?;
                let stored: retention::StoredHistoryEvent =
                    serde_json::from_str(&json).map_err(|error| {
                        GatewayError::ChainError(format!(
                            "failed to deserialize execution history: {error}"
                        ))
                    })?;
                let sequence = canonical
                    .rsplit(':')
                    .next()
                    .and_then(|sequence| sequence.parse::<u64>().ok());
                if (explicit_expired
                    && explicit.as_ref().is_some_and(|intent| {
                        sequence.is_some_and(|sequence| sequence <= intent.high_water)
                    }))
                    || (native_expired
                        && native.as_ref().is_some_and(|intent| {
                            sequence.is_some_and(|sequence| sequence <= intent.high_water)
                        }))
                {
                    continue;
                }
                if let Some(membership) = &stored.retention {
                    let key = membership.key(namespace, tenant, execution_id)?;
                    if membership.expired(self, &key, &mut retention_cache).await? {
                        continue;
                    }
                }
                events.push(stored.event);
            }
            if cursor.is_none() {
                break;
            }
        }
        Ok(ExecutionHistoryPage {
            history: ExecutionHistory { events },
            next_cursor: cursor,
            examined,
        })
    }
}
