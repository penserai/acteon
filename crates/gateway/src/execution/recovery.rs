//! Canonical chain repairs shared by bounded discovery and explicit maintenance.
//! Each duty reloads current state; a discovery hint never authorizes an effect.

use std::{sync::LazyLock, time::Duration};

use acteon_core::{ChainState, ChainStatus};
use acteon_state::{KeyKind, StateKey, repair::RepairQueue};

use crate::{Gateway, GatewayError};

pub(crate) static CHAIN_REPAIR_QUEUE: LazyLock<RepairQueue> =
    LazyLock::new(|| RepairQueue::new("chains").expect("static chain repair domain is valid"));

pub(crate) struct ChainRepairResult {
    pub repaired: usize,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug)]
enum Duty {
    Discovery,
    ParentCancellation,
    CancellationHandoff,
    TaskProjection,
    TerminalAudit,
    TerminalHistory,
}

impl Gateway {
    /// Explicit full maintenance sweep. Periodic recovery uses the same record
    /// operations through a coordinated bounded traversal.
    pub async fn reconcile_chain_discovery(&self) -> Result<usize, GatewayError> {
        let discovery = self.repair_chain_population(Duty::Discovery).await;
        let mut first_error = None;
        for (key, _) in self.state.scan_keys_by_kind(KeyKind::PendingChains).await? {
            if let Err(error) = self.repair_pending_chain_hint(&key).await {
                first_error.get_or_insert(error);
            }
        }
        // A committed parent cancellation may have been interrupted before its
        // child walk. The child's authoritative reverse relation repairs it.
        if let Err(error) = self.repair_chain_population(Duty::ParentCancellation).await {
            first_error.get_or_insert(error);
        }
        let repaired = discovery?;
        first_error.map_or(Ok(repaired), Err)
    }

    /// Retry durable cancellation outboxes. Legacy cancellations without an
    /// outbox are not replayed because prior side effects cannot be inferred.
    pub async fn reconcile_chain_cancellation_handoffs(&self) -> Result<usize, GatewayError> {
        self.repair_chain_population(Duty::CancellationHandoff)
            .await
    }

    /// Reapply terminal state to linked tasks after an interrupted bridge write.
    pub async fn reconcile_chain_task_projections(&self) -> Result<usize, GatewayError> {
        self.repair_chain_population(Duty::TaskProjection).await
    }

    /// Recreate missing audits under their stable chain-derived identities.
    pub async fn reconcile_chain_terminal_audits(&self) -> Result<usize, GatewayError> {
        if self.audit.is_none() {
            return Ok(0);
        }
        self.repair_chain_population(Duty::TerminalAudit).await
    }

    /// Finish receipt-backed terminal history writes without allocating a new
    /// event identity after an uncertain acknowledgement.
    pub async fn reconcile_chain_terminal_histories(&self) -> Result<usize, GatewayError> {
        self.repair_chain_population(Duty::TerminalHistory).await
    }

    async fn repair_chain_population(&self, duty: Duty) -> Result<usize, GatewayError> {
        let mut repaired = 0;
        let mut first_error = None;
        for (key, _) in self.state.scan_keys_by_kind(KeyKind::Chain).await? {
            match self.repair_chain_duty(&key, duty).await {
                Ok(changed) => repaired += usize::from(changed),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(repaired), Err)
    }

    /// Apply every independent duty for one discovered canonical key. Failures
    /// do not suppress other repairs. Success is not an execution admission.
    pub(crate) async fn repair_chain_record(
        &self,
        key: &str,
    ) -> Result<ChainRepairResult, GatewayError> {
        let mut repaired = 0;
        let mut first_error = None;
        for duty in [
            Duty::Discovery,
            Duty::ParentCancellation,
            Duty::CancellationHandoff,
            Duty::TaskProjection,
            Duty::TerminalAudit,
            Duty::TerminalHistory,
        ] {
            match self.repair_chain_duty(key, duty).await {
                Ok(changed) => repaired += usize::from(changed),
                Err(error) => {
                    tracing::warn!(%error, ?duty, key, "chain repair duty failed; other duties continue");
                    first_error.get_or_insert(error);
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        // A leased notification is unfinished work, not a successful no-op.
        // Keep its ticket so the fast worker revisits it after lease expiry.
        let complete = if let Some((namespace, tenant, id)) = identity(key, &KeyKind::Chain) {
            self.get_chain_status(namespace, tenant, id)
                .await?
                .is_none_or(|chain| {
                    chain.status != ChainStatus::Cancelled
                        || chain
                            .cancellation_handoff
                            .as_ref()
                            .is_none_or(|handoff| handoff.completed_at.is_some())
                })
        } else {
            true
        };
        Ok(ChainRepairResult { repaired, complete })
    }

    async fn repair_chain_duty(&self, key: &str, duty: Duty) -> Result<bool, GatewayError> {
        let Some((namespace, tenant, id)) = identity(key, &KeyKind::Chain) else {
            return Ok(false);
        };
        if matches!(duty, Duty::Discovery) {
            return self
                .repair_chain_discovery_record(namespace, tenant, id)
                .await;
        }
        let Some(mut chain) = self.get_chain_status(namespace, tenant, id).await? else {
            return Ok(false);
        };
        match duty {
            Duty::Discovery => unreachable!("discovery reloads under its execution lock"),
            Duty::ParentCancellation => self.repair_child_cancellation(&chain).await,
            Duty::CancellationHandoff => {
                if chain.status != ChainStatus::Cancelled
                    || chain
                        .cancellation_handoff
                        .as_ref()
                        .is_none_or(|handoff| handoff.completed_at.is_some())
                {
                    return Ok(false);
                }
                Box::pin(self.deliver_chain_cancellation_handoff(namespace, tenant, id)).await
            }
            Duty::TaskProjection => {
                if chain.status.is_active() || chain.task_id.is_none() {
                    return Ok(false);
                }
                self.project_chain_to_task_checked(&chain).await
            }
            Duty::TerminalAudit => self.repair_terminal_chain_audit(&chain).await,
            Duty::TerminalHistory => {
                let Some(event) = Self::persisted_terminal_chain_outcome(&chain)
                    .and_then(|outcome| Self::terminal_chain_history_event(&chain, outcome))
                else {
                    return Ok(false);
                };
                if chain.history_retention.is_none()
                    && chain.dispatch_receipt_id.is_none()
                    && self.completed_chain_ttl.is_some()
                {
                    let key = StateKey::new(namespace, tenant, KeyKind::Chain, id);
                    self.persist_chain_state(&key, &mut chain, self.completed_chain_ttl)
                        .await?;
                } else {
                    self.finish_chain_history_retention(&mut chain).await?;
                }
                self.append_chain_terminal_history(&chain, event, self.completed_chain_ttl)
                    .await
            }
        }
    }

    async fn repair_chain_discovery_record(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<bool, GatewayError> {
        let guard = self
            .lock
            .acquire(
                &format!("chain:{id}"),
                Duration::from_secs(30),
                Duration::from_secs(5),
            )
            .await
            .map_err(|error| GatewayError::LockFailed(error.to_string()))?;
        let result = async {
            if let Some(chain) = self.get_chain_status(namespace, tenant, id).await? {
                self.repair_execution_listing_index(&chain).await?;
                self.repair_chain_child_index(&chain).await?;
                if chain.status.is_active() {
                    self.repair_chain_discovery(&chain).await?;
                    return Ok(true);
                }
                self.cleanup_pending_chain(namespace, tenant, id).await?;
            }
            Ok(false)
        }
        .await;
        guard
            .release()
            .await
            .map_err(|error| GatewayError::LockFailed(error.to_string()))?;
        result
    }

    pub(crate) async fn repair_pending_chain_hint(&self, key: &str) -> Result<(), GatewayError> {
        let Some((namespace, tenant, id)) = identity(key, &KeyKind::PendingChains) else {
            return Ok(());
        };
        if self
            .get_chain_status(namespace, tenant, id)
            .await?
            .is_some_and(|chain| chain.status.is_active())
        {
            return Ok(());
        }
        self.cleanup_pending_chain(namespace, tenant, id).await
    }

    async fn repair_child_cancellation(&self, child: &ChainState) -> Result<bool, GatewayError> {
        if !child.status.is_active() {
            return Ok(false);
        }
        let Some(parent_id) = child.parent_chain_id.as_deref() else {
            return Ok(false);
        };
        let Some(parent) = self
            .get_chain_status(&child.namespace, &child.tenant, parent_id)
            .await?
        else {
            return Ok(false);
        };
        if parent.status != ChainStatus::Cancelled {
            return Ok(false);
        }
        Box::pin(self.cancel_chain_with_cascade(
            &child.namespace,
            &child.tenant,
            &child.chain_id,
            Some(format!("parent chain {parent_id} cancelled")),
            parent.cancelled_by,
            false,
        ))
        .await?;
        Ok(true)
    }

    async fn repair_terminal_chain_audit(&self, chain: &ChainState) -> Result<bool, GatewayError> {
        let Some(outcome) = Self::persisted_terminal_chain_outcome(chain) else {
            return Ok(false);
        };
        let Some(audit) = &self.audit else {
            return Ok(false);
        };
        let audit_id = format!("chain-terminal-{}", chain.chain_id);
        if audit
            .get_by_id(&audit_id)
            .await
            .map_err(|error| GatewayError::ChainError(error.to_string()))?
            .is_some()
        {
            return Ok(false);
        }
        self.reconcile_chain_terminal_audit(chain, outcome).await;
        if audit
            .get_by_id(&audit_id)
            .await
            .map_err(|error| GatewayError::ChainError(error.to_string()))?
            .is_none()
        {
            return Err(GatewayError::ChainError(
                "terminal audit replay was not acknowledged".into(),
            ));
        }
        Ok(true)
    }
}

fn identity<'a>(key: &'a str, kind: &KeyKind) -> Option<(&'a str, &'a str, &'a str)> {
    let mut parts = key.splitn(4, ':');
    let namespace = parts.next()?;
    let tenant = parts.next()?;
    if parts.next()? != kind.as_str() {
        return None;
    }
    Some((namespace, tenant, parts.next()?))
}
