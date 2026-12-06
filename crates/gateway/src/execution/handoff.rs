use super::*;

impl Gateway {
    pub(crate) async fn try_chain_cancellation_handoff(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) {
        if let Err(error) =
            Box::pin(self.deliver_chain_cancellation_handoff(namespace, tenant, chain_id)).await
        {
            warn!(%error, %chain_id, "chain cancellation notification retained for retry");
        }
    }

    async fn claim_chain_cancellation_handoff(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<Option<ChainState>, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
        for _ in 0..MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS {
            let Some(mut chain) = self.get_chain_status(namespace, tenant, chain_id).await? else {
                return Ok(None);
            };
            if chain.status != ChainStatus::Cancelled {
                return Ok(None);
            }
            let Some(handoff) = chain.cancellation_handoff.as_mut() else {
                return Ok(None);
            };
            let now = self.clock.now();
            if handoff.completed_at.is_some() || handoff.lease_expires_at.is_some_and(|at| at > now)
            {
                return Ok(None);
            }
            handoff.lease_token = Some(uuid::Uuid::new_v4().to_string());
            handoff.lease_expires_at =
                Some(now + chrono::Duration::seconds(CANCELLATION_HANDOFF_LEASE_SECONDS));
            match self
                .persist_chain_state(&chain_key, &mut chain, self.completed_chain_ttl)
                .await
            {
                Ok(()) => return Ok(Some(chain)),
                Err(GatewayError::ChainError(message))
                    if message == "chain changed during update" => {}
                Err(error) => return Err(error),
            }
        }
        Err(GatewayError::ChainError(
            "cancellation notification claim contention".into(),
        ))
    }

    /// Only the current, unexpired claimant can release or acknowledge a
    /// cancellation notification delivery.
    async fn update_chain_cancellation_handoff(
        &self,
        chain: &ChainState,
        token: &str,
        delivered: bool,
    ) -> Result<(), GatewayError> {
        let chain_key = StateKey::new(
            chain.namespace.as_str(),
            chain.tenant.as_str(),
            KeyKind::Chain,
            &chain.chain_id,
        );
        for _ in 0..MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS {
            let Some(mut current) = self
                .get_chain_status(&chain.namespace, &chain.tenant, &chain.chain_id)
                .await?
            else {
                break;
            };
            if current.status != ChainStatus::Cancelled {
                break;
            }
            let Some(handoff) = current.cancellation_handoff.as_mut() else {
                break;
            };
            let now = self.clock.now();
            if handoff.lease_token.as_deref() != Some(token)
                || handoff.lease_expires_at.is_none_or(|at| at <= now)
            {
                break;
            }
            if delivered {
                handoff.completed_at = Some(now);
            }
            handoff.lease_token = None;
            handoff.lease_expires_at = None;
            match self
                .persist_chain_state(&chain_key, &mut current, self.completed_chain_ttl)
                .await
            {
                Ok(()) => return Ok(()),
                Err(GatewayError::ChainError(message))
                    if message == "chain changed during update" => {}
                Err(error) => return Err(error),
            }
        }
        Err(GatewayError::ChainError(
            "cancellation notification handoff ownership lost".into(),
        ))
    }

    async fn keep_chain_cancellation_handoff_lease(
        &self,
        chain: &ChainState,
        token: &str,
        delivery: impl Future<Output = Result<(), GatewayError>>,
    ) -> Result<(), GatewayError> {
        tokio::pin!(delivery);
        loop {
            tokio::select! {
                result = &mut delivery => return result,
                () = self.clock.sleep(Duration::from_secs(20)) => {
                    // A successful renewal preserves the claim without
                    // acknowledging it. The actual acknowledgement remains a
                    // separate CAS after provider execution.
                    self.renew_chain_cancellation_handoff_lease(chain, token).await?;
                }
            }
        }
    }

    async fn renew_chain_cancellation_handoff_lease(
        &self,
        chain: &ChainState,
        token: &str,
    ) -> Result<(), GatewayError> {
        let chain_key = StateKey::new(
            chain.namespace.as_str(),
            chain.tenant.as_str(),
            KeyKind::Chain,
            &chain.chain_id,
        );
        for _ in 0..MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS {
            let Some(mut current) = self
                .get_chain_status(&chain.namespace, &chain.tenant, &chain.chain_id)
                .await?
            else {
                break;
            };
            let Some(handoff) = current.cancellation_handoff.as_mut() else {
                break;
            };
            let now = self.clock.now();
            if current.status != ChainStatus::Cancelled
                || handoff.lease_token.as_deref() != Some(token)
                || handoff.lease_expires_at.is_none_or(|at| at <= now)
            {
                break;
            }
            handoff.lease_expires_at =
                Some(now + chrono::Duration::seconds(CANCELLATION_HANDOFF_LEASE_SECONDS));
            match self
                .persist_chain_state(&chain_key, &mut current, self.completed_chain_ttl)
                .await
            {
                Ok(()) => return Ok(()),
                Err(GatewayError::ChainError(message))
                    if message == "chain changed during update" => {}
                Err(error) => return Err(error),
            }
        }
        Err(GatewayError::ChainError(
            "cancellation notification handoff ownership lost".into(),
        ))
    }

    pub(super) async fn deliver_chain_cancellation_handoff(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<bool, GatewayError> {
        let Some(chain) = self
            .claim_chain_cancellation_handoff(namespace, tenant, chain_id)
            .await?
        else {
            return Ok(false);
        };
        let handoff = chain
            .cancellation_handoff
            .as_ref()
            .expect("claimed cancellation handoff");
        let token = handoff
            .lease_token
            .as_deref()
            .expect("claimed handoff token");
        let mut notification = Action::new(
            namespace,
            tenant,
            handoff.provider.clone(),
            handoff.action_type.clone(),
            serde_json::json!({
                "chain_id": chain.chain_id,
                "chain_name": chain.chain_name,
                "cancel_reason": chain.cancel_reason,
                "cancelled_by": chain.cancelled_by,
                "current_step": chain.current_step,
                "total_steps": chain.total_steps,
                "cancelled_at": chain.updated_at.to_rfc3339(),
            }),
        );
        notification.id = handoff.delivery_id.clone().into();
        notification.created_at = chain.updated_at;
        let delivery = async {
            match self.dispatch(notification, None).await? {
                ActionOutcome::Failed(error) => Err(GatewayError::ChainError(format!(
                    "cancellation notification dispatch failed: {}",
                    error.message
                ))),
                ActionOutcome::Throttled { .. } | ActionOutcome::CircuitOpen { .. } => {
                    Err(GatewayError::ChainError(
                        "cancellation notification dispatch was not accepted".into(),
                    ))
                }
                _ => Ok(()),
            }
        };
        match Box::pin(self.keep_chain_cancellation_handoff_lease(&chain, token, delivery)).await {
            Ok(()) => {
                self.update_chain_cancellation_handoff(&chain, token, true)
                    .await?;
                Ok(true)
            }
            Err(error) => {
                if let Err(release_error) = self
                    .update_chain_cancellation_handoff(&chain, token, false)
                    .await
                {
                    warn!(%release_error, %chain_id, "failed to release cancellation notification claim");
                }
                Err(error)
            }
        }
    }
}
