use super::evidence::*;
use super::*;

/// Adapter-independent reader for retained outbound evidence. Old and
/// orphaned epochs remain visible after configuration changes, but the reader
/// has no credential or operation that can replay them.
pub struct FederationDeliveryEvidenceReader {
    state: Arc<dyn StateStore>,
    clock: Arc<dyn Clock>,
    encryptor: Option<Arc<PayloadEncryptor>>,
}

impl FederationDeliveryEvidenceReader {
    #[must_use]
    pub fn new(
        state: Arc<dyn StateStore>,
        clock: Arc<dyn Clock>,
        encryptor: Option<Arc<PayloadEncryptor>>,
    ) -> Self {
        Self {
            state,
            clock,
            encryptor,
        }
    }

    pub async fn list_evidence(
        &self,
        namespace: &str,
        tenant: &str,
        after: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<FederationDeliveryEvidence>, FederationTransportError> {
        if namespace.is_empty() || tenant.is_empty() || !(1..=500).contains(&limit) {
            return Err(FederationTransportError::Invalid);
        }
        let cursor = after.map(|delivery_id| {
            StateKey::new(
                namespace,
                tenant,
                KeyKind::Custom(FEDERATION_DELIVERY_KIND.into()),
                delivery_id.to_string(),
            )
            .canonical()
        });
        let page = self
            .state
            .scan_keys_page(
                namespace,
                tenant,
                KeyKind::Custom(FEDERATION_DELIVERY_KIND.into()),
                None,
                cursor.as_deref(),
                limit,
            )
            .await
            .map_err(|_| FederationTransportError::Unavailable)?;
        let now_ms = self.clock.now().timestamp_millis();
        if now_ms < 0 {
            return Err(FederationTransportError::Invalid);
        }
        let mut evidence = Vec::new();
        for (_, raw) in page.entries {
            let record = decode_evidence_record(self.encryptor.as_ref(), &raw)?;
            evidence.push(project_evidence(&record, now_ms)?);
        }
        Ok(evidence)
    }

    pub async fn get_evidence(
        &self,
        namespace: &str,
        tenant: &str,
        delivery_id: Uuid,
    ) -> Result<Option<FederationDeliveryEvidence>, FederationTransportError> {
        if namespace.is_empty() || tenant.is_empty() || delivery_id.is_nil() {
            return Err(FederationTransportError::Invalid);
        }
        let key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(FEDERATION_DELIVERY_KIND.into()),
            delivery_id.to_string(),
        );
        let Some(raw) = self
            .state
            .get(&key)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
        else {
            return Ok(None);
        };
        let record = decode_evidence_record(self.encryptor.as_ref(), &raw)?;
        if record.delivery_id != delivery_id
            || record.parent.namespace() != namespace
            || record.parent.tenant() != tenant
        {
            return Err(FederationTransportError::Conflict);
        }
        let now_ms = self.clock.now().timestamp_millis();
        if now_ms < 0 {
            return Err(FederationTransportError::Invalid);
        }
        project_evidence(&record, now_ms).map(Some)
    }
}

/// Adapter-independent mutation boundary for operator reconciliation. It can
/// only stop local recovery of an already ambiguous delivery; it has no
/// endpoint, credential, signed request, or replay operation.
pub struct FederationDeliveryReconciler {
    state: Arc<dyn StateStore>,
    clock: Arc<dyn Clock>,
    encryptor: Option<Arc<PayloadEncryptor>>,
}

/// Trusted mutation boundary for peer finality. It owns no peer endpoint,
/// credential or replay adapter; public fields cannot select its verifiers.
pub struct FederationDeliveryFinalityReconciler {
    state: Arc<dyn StateStore>,
    clock: Arc<dyn Clock>,
    encryptor: Option<Arc<PayloadEncryptor>>,
    verifiers: BTreeMap<String, Arc<dyn FederationFinalityVerifier>>,
}

impl FederationDeliveryReconciler {
    #[must_use]
    pub fn new(
        state: Arc<dyn StateStore>,
        clock: Arc<dyn Clock>,
        encryptor: Option<Arc<PayloadEncryptor>>,
    ) -> Self {
        Self {
            state,
            clock,
            encryptor,
        }
    }

    /// Terminally stop local recovery while retaining the unknown peer
    /// outcome. The trusted host must derive `abandonment` from independently
    /// authenticated reconciliation authority immediately before this call.
    pub async fn abandon(
        &self,
        namespace: &str,
        tenant: &str,
        delivery_id: Uuid,
        expected_source: &acteon_core::PrincipalIdentity,
        abandonment: FederationDeliveryAbandonment,
    ) -> Result<FederationDeliveryEvidence, FederationTransportError> {
        if namespace.is_empty()
            || tenant.is_empty()
            || delivery_id.is_nil()
            || !valid_abandonment(&abandonment)
        {
            return Err(FederationTransportError::Invalid);
        }
        let key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(FEDERATION_DELIVERY_KIND.into()),
            delivery_id.to_string(),
        );
        let (raw, version) = self
            .state
            .get_versioned(&key)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
            .ok_or(FederationTransportError::Conflict)?;
        let mut record = decode_evidence_record(self.encryptor.as_ref(), &raw)?;
        let envelope = record
            .envelope
            .envelope()
            .map_err(|_| FederationTransportError::Conflict)?;
        if record.delivery_id != delivery_id
            || record.parent.namespace() != namespace
            || record.parent.tenant() != tenant
            || &envelope.source != expected_source
            || abandonment.recorded_at_ms < record.created_at_ms
        {
            return Err(FederationTransportError::Conflict);
        }
        let now_ms = self.clock.now().timestamp_millis();
        if now_ms < 0 || abandonment.recorded_at_ms > now_ms {
            return Err(FederationTransportError::Invalid);
        }
        let (stage, receipt) = match &record.state {
            DeliveryState::ImportUncertain => (FederationDeliveryStage::Import, None),
            DeliveryState::InvokeUncertain { receipt } => {
                (FederationDeliveryStage::Invoke, Some(receipt.clone()))
            }
            DeliveryState::Importing {
                claim_expires_at_ms,
                ..
            } if now_ms >= *claim_expires_at_ms => (FederationDeliveryStage::Import, None),
            DeliveryState::Invoking {
                receipt,
                claim_expires_at_ms,
                ..
            } if now_ms >= *claim_expires_at_ms => {
                (FederationDeliveryStage::Invoke, Some(receipt.clone()))
            }
            DeliveryState::Abandoned {
                abandonment: existing,
                ..
            } if existing == &abandonment => return project_evidence(&record, now_ms),
            _ => return Err(FederationTransportError::Conflict),
        };
        record.state = DeliveryState::Abandoned {
            stage,
            receipt,
            abandonment,
        };
        match self
            .state
            .compare_and_swap(
                &key,
                version,
                &encode_evidence_record(self.encryptor.as_ref(), &record)?,
                None,
            )
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
        {
            CasResult::Ok => project_evidence(&record, now_ms),
            CasResult::Conflict { .. } => Err(FederationTransportError::Conflict),
        }
    }
}

impl FederationDeliveryFinalityReconciler {
    /// Install a bounded verifier set keyed by the immutable outbound binding
    /// digest. Empty installations are rejected so this boundary cannot appear
    /// enabled while accepting no qualified source.
    pub fn new_trusted(
        state: Arc<dyn StateStore>,
        clock: Arc<dyn Clock>,
        encryptor: Option<Arc<PayloadEncryptor>>,
        verifiers: BTreeMap<String, Arc<dyn FederationFinalityVerifier>>,
    ) -> Result<Self, FederationTransportError> {
        if verifiers.is_empty()
            || verifiers.len() > 128
            || verifiers.iter().any(|(binding, verifier)| {
                !valid_digest(binding)
                    || !valid_text(verifier.source_id(), 255)
                    || !valid_text(verifier.qualification_ref(), 255)
                    || !valid_text(verifier.revision(), 120)
            })
        {
            return Err(FederationTransportError::Invalid);
        }
        Ok(Self {
            state,
            clock,
            encryptor,
            verifiers,
        })
    }

    /// Return correlation only for an ambiguous stage (or an expired active
    /// claim). Known results and stages that never crossed the boundary are not
    /// eligible for external finality.
    pub async fn correlation(
        &self,
        namespace: &str,
        tenant: &str,
        delivery_id: Uuid,
        expected_source: &acteon_core::PrincipalIdentity,
    ) -> Result<FederationFinalityCorrelation, FederationTransportError> {
        let (record, _) = self
            .load(namespace, tenant, delivery_id, expected_source)
            .await?;
        self.correlation_for_record(&record)
    }

    /// Verify and durably attach one stage result. This method never calls the
    /// peer. Exact proof replay is idempotent; a different result for the same
    /// stage conflicts.
    pub async fn reconcile(
        &self,
        namespace: &str,
        tenant: &str,
        delivery_id: Uuid,
        expected_source: &acteon_core::PrincipalIdentity,
        proof: &[u8],
        acceptance: FederationFinalityAcceptance,
    ) -> Result<FederationDeliveryEvidence, FederationTransportError> {
        if proof.is_empty()
            || proof.len() > MAX_FEDERATION_FINALITY_PROOF_BYTES
            || !valid_finality_acceptance(&acceptance)
        {
            return Err(FederationTransportError::Invalid);
        }
        let proof_digest = format!("{:x}", Sha256::digest(proof));
        for _ in 0..3 {
            let (mut record, version) = self
                .load(namespace, tenant, delivery_id, expected_source)
                .await?;
            let now_ms = self.now_ms()?;
            if acceptance.accepted_at_ms < record.created_at_ms
                || acceptance.accepted_at_ms > now_ms
            {
                return Err(FederationTransportError::Invalid);
            }
            let verifier = self
                .verifiers
                .get(&record.binding_digest)
                .ok_or(FederationTransportError::Refused)?;
            if let Some(existing) = record
                .reconciliations
                .iter()
                .find(|entry| entry.proof_digest == proof_digest)
            {
                let accepted_finality = verifier.verify(&existing.correlation, proof)?;
                if existing.source_id != verifier.source_id()
                    || existing.qualification_ref != verifier.qualification_ref()
                    || existing.verifier_revision != verifier.revision()
                    || !same_peer_finality(&existing.finality, &accepted_finality)?
                {
                    return Err(FederationTransportError::Conflict);
                }
                return project_evidence(&record, self.now_ms()?);
            }
            let correlation = self.correlation_for_record(&record)?;
            if record
                .reconciliations
                .iter()
                .any(|entry| entry.correlation.stage == correlation.stage)
            {
                return Err(FederationTransportError::Conflict);
            }
            let finality = verifier.verify(&correlation, proof)?;
            validate_peer_finality(&record, &correlation, &finality)?;
            apply_peer_finality(&mut record, &finality);
            record
                .reconciliations
                .push(FederationDeliveryReconciliation {
                    correlation,
                    finality,
                    source_id: verifier.source_id().into(),
                    qualification_ref: verifier.qualification_ref().into(),
                    verifier_revision: verifier.revision().into(),
                    proof: proof.to_vec(),
                    proof_digest: proof_digest.clone(),
                    acceptance: acceptance.clone(),
                });
            let key = delivery_key(namespace, tenant, delivery_id);
            match self
                .state
                .compare_and_swap(
                    &key,
                    version,
                    &encode_evidence_record(self.encryptor.as_ref(), &record)?,
                    None,
                )
                .await
                .map_err(|_| FederationTransportError::Unavailable)?
            {
                CasResult::Ok => return project_evidence(&record, now_ms),
                CasResult::Conflict { .. } => {}
            }
        }
        Err(FederationTransportError::Unavailable)
    }

    async fn load(
        &self,
        namespace: &str,
        tenant: &str,
        delivery_id: Uuid,
        expected_source: &acteon_core::PrincipalIdentity,
    ) -> Result<(DeliveryRecord, u64), FederationTransportError> {
        if namespace.is_empty() || tenant.is_empty() || delivery_id.is_nil() {
            return Err(FederationTransportError::Invalid);
        }
        let key = delivery_key(namespace, tenant, delivery_id);
        let (raw, version) = self
            .state
            .get_versioned(&key)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
            .ok_or(FederationTransportError::Conflict)?;
        let record = decode_evidence_record(self.encryptor.as_ref(), &raw)?;
        let envelope = record
            .envelope
            .envelope()
            .map_err(|_| FederationTransportError::Conflict)?;
        if record.delivery_id != delivery_id
            || record.parent.namespace() != namespace
            || record.parent.tenant() != tenant
            || &envelope.source != expected_source
        {
            return Err(FederationTransportError::Conflict);
        }
        Ok((record, version))
    }

    fn correlation_for_record(
        &self,
        record: &DeliveryRecord,
    ) -> Result<FederationFinalityCorrelation, FederationTransportError> {
        let now_ms = self.now_ms()?;
        let stage = match &record.state {
            DeliveryState::ImportUncertain => FederationDeliveryStage::Import,
            DeliveryState::Importing {
                claim_expires_at_ms,
                ..
            } if now_ms >= *claim_expires_at_ms => FederationDeliveryStage::Import,
            DeliveryState::InvokeUncertain { .. } => FederationDeliveryStage::Invoke,
            DeliveryState::Invoking {
                claim_expires_at_ms,
                ..
            } if now_ms >= *claim_expires_at_ms => FederationDeliveryStage::Invoke,
            _ => return Err(FederationTransportError::Conflict),
        };
        finality_correlation(record, stage)
    }

    fn now_ms(&self) -> Result<i64, FederationTransportError> {
        let now_ms = self.clock.now().timestamp_millis();
        (now_ms >= 0)
            .then_some(now_ms)
            .ok_or(FederationTransportError::Invalid)
    }
}
