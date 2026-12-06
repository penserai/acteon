use super::evidence::*;
use super::*;

impl DurableFederationTransport {
    pub fn new_trusted(
        dependencies: FederationTransportDependencies,
        adapter: Arc<dyn FederationTransportAdapter>,
        timeout: Duration,
    ) -> Result<Self, FederationTransportError> {
        if timeout.is_zero()
            || !valid_text(adapter.revision(), 120)
            || !valid_digest(adapter.binding_digest())
        {
            return Err(FederationTransportError::Invalid);
        }
        Ok(Self {
            dependencies,
            adapter,
            timeout,
        })
    }

    /// List this adapter binding's retained delivery evidence in stable ID
    /// order. The scan is scope-local and the result is strictly bounded.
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
        let mut records = self
            .dependencies
            .state
            .scan_keys(
                namespace,
                tenant,
                KeyKind::Custom(FEDERATION_DELIVERY_KIND.into()),
                None,
            )
            .await
            .map_err(|_| FederationTransportError::Unavailable)?;
        records.sort_by(|left, right| left.0.cmp(&right.0));
        let mut evidence = Vec::new();
        for (_, raw) in records {
            let Some(record) = self.decode_matching(&raw)? else {
                continue;
            };
            if after.is_some_and(|cursor| record.delivery_id <= cursor) {
                continue;
            }
            evidence.push(self.evidence(&record)?);
            if evidence.len() == limit {
                break;
            }
        }
        Ok(evidence)
    }

    /// Persist exact signed bytes before importing or invoking. Repeated calls
    /// never resend an ambiguous stage. A known import may safely advance to
    /// invocation because the invocation has not yet been delivered.
    pub async fn submit(
        &self,
        intent: FederationDeliveryIntent<'_>,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        self.register(intent).await?;
        self.deliver_registered(intent).await
    }

    /// Retain the exact intent without crossing the network boundary. A host
    /// can then atomically reserve current local authority before calling
    /// `deliver_registered` with the same intent.
    pub async fn register(
        &self,
        intent: FederationDeliveryIntent<'_>,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let expected = self.prepare(intent)?;
        let key = Self::key(&expected);
        self.dependencies
            .state
            .check_and_set(&key, &self.encode(&expected)?, None)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?;
        self.observe_record(&key, &expected).await
    }

    /// Cross the network only after a trusted host has established any local
    /// permit, budget and closure reservation required for this exact intent.
    /// Missing durable intent is a conflict and no adapter call is made.
    pub async fn deliver_registered(
        &self,
        intent: FederationDeliveryIntent<'_>,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let expected = self.prepare(intent)?;
        let key = Self::key(&expected);
        if self
            .dependencies
            .state
            .get(&key)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
            .is_none()
        {
            return Err(FederationTransportError::Conflict);
        }
        for _ in 0..3 {
            let receipt = self.advance(&key, &expected, false).await?;
            if !matches!(receipt.status, FederationDeliveryStatus::Imported { .. }) {
                return Ok(receipt);
            }
        }
        Err(FederationTransportError::Unavailable)
    }

    /// Record a definitive host-side refusal while no call for the current
    /// stage is in flight or ambiguous. This cannot overwrite uncertain or
    /// accepted remote evidence.
    pub async fn refuse_registered(
        &self,
        intent: FederationDeliveryIntent<'_>,
        code: &str,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        if !valid_code(code) {
            return Err(FederationTransportError::Invalid);
        }
        let expected = self.prepare(intent)?;
        let key = Self::key(&expected);
        let (current, version) = self
            .load_versioned(&key)
            .await?
            .ok_or(FederationTransportError::Conflict)?;
        self.same_intent(&current, &expected)?;
        let stage = match &current.state {
            DeliveryState::Registered => FederationDeliveryStage::Import,
            DeliveryState::Imported { .. } => FederationDeliveryStage::Invoke,
            DeliveryState::Accepted { .. }
            | DeliveryState::Rejected { .. }
            | DeliveryState::Abandoned { .. } => {
                return Ok(Self::receipt(&current));
            }
            DeliveryState::Importing { .. }
            | DeliveryState::ImportUncertain
            | DeliveryState::Invoking { .. }
            | DeliveryState::InvokeUncertain { .. } => {
                return Err(FederationTransportError::Conflict);
            }
        };
        self.reject_without_delivery(&key, current, version, stage, code)
            .await
    }

    /// Inspect the exact durable intent without issuing network traffic.
    pub async fn observe(
        &self,
        intent: FederationDeliveryIntent<'_>,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let expected = self.prepare(intent)?;
        self.observe_record(&Self::key(&expected), &expected).await
    }

    /// Recover an ambiguous or expired claimed stage only for an adapter whose
    /// exact protocol binding is qualified as replay-idempotent.
    pub async fn replay_idempotent(
        &self,
        intent: FederationDeliveryIntent<'_>,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        if !self.adapter.exact_replay_idempotent() {
            return Err(FederationTransportError::Refused);
        }
        let expected = self.prepare(intent)?;
        let key = Self::key(&expected);
        if self
            .dependencies
            .state
            .get(&key)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
            .is_none()
        {
            return Err(FederationTransportError::Conflict);
        }
        for _ in 0..3 {
            let receipt = self.advance(&key, &expected, true).await?;
            if !matches!(receipt.status, FederationDeliveryStatus::Imported { .. }) {
                return Ok(receipt);
            }
        }
        Err(FederationTransportError::Unavailable)
    }

    async fn advance(
        &self,
        key: &StateKey,
        expected: &DeliveryRecord,
        replay: bool,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let (record, version) = self
            .load_versioned(key)
            .await?
            .ok_or(FederationTransportError::Unavailable)?;
        self.same_intent(&record, expected)?;
        match &record.capability {
            CapabilityNegotiationState::Pending => {
                return self.claim_capability(key, expected, record, version).await;
            }
            CapabilityNegotiationState::Negotiating {
                claim_expires_at_ms,
                ..
            } if self.claim_expired(*claim_expires_at_ms) => {
                return self.claim_capability(key, expected, record, version).await;
            }
            CapabilityNegotiationState::Negotiating { .. } => {
                return Ok(Self::receipt(&record));
            }
            CapabilityNegotiationState::Accepted { evidence }
                if matches!(&record.state, DeliveryState::Registered)
                    && self.now_ms()? >= evidence.expires_at_ms =>
            {
                return self.claim_capability(key, expected, record, version).await;
            }
            CapabilityNegotiationState::Accepted { .. } => {}
        }
        match &record.state {
            DeliveryState::Registered => self.claim_import(key, record, version).await,
            DeliveryState::Imported { .. } => self.claim_invoke(key, record, version).await,
            DeliveryState::ImportUncertain if replay => {
                self.claim_import(key, record, version).await
            }
            DeliveryState::InvokeUncertain { .. } if replay => {
                self.claim_invoke(key, record, version).await
            }
            DeliveryState::Importing {
                claim_expires_at_ms,
                ..
            } if replay && self.claim_expired(*claim_expires_at_ms) => {
                self.claim_import(key, record, version).await
            }
            DeliveryState::Invoking {
                claim_expires_at_ms,
                ..
            } if replay && self.claim_expired(*claim_expires_at_ms) => {
                self.claim_invoke(key, record, version).await
            }
            _ => Ok(Self::receipt(&record)),
        }
    }

    async fn claim_capability(
        &self,
        key: &StateKey,
        expected: &DeliveryRecord,
        current: DeliveryRecord,
        version: u64,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        if !matches!(&current.state, DeliveryState::Registered) {
            return Err(FederationTransportError::Conflict);
        }
        let now_ms = self.now_ms()?;
        let envelope = current
            .envelope
            .envelope()
            .map_err(|_| FederationTransportError::Conflict)?;
        let mut claimed = current.clone();
        claimed.capability = CapabilityNegotiationState::Negotiating {
            claim_id: Uuid::new_v4(),
            claim_expires_at_ms: self.claim_deadline(now_ms),
        };
        if !matches!(
            self.dependencies
                .state
                .compare_and_swap(key, version, &self.encode(&claimed)?, None)
                .await
                .map_err(|_| FederationTransportError::Unavailable)?,
            CasResult::Ok
        ) {
            return self.observe_record(key, expected).await;
        }
        let disposition = acteon_time::timeout(
            self.dependencies.clock.as_ref(),
            self.timeout,
            self.adapter.negotiate(FederationCapabilityRequest {
                endpoint: &claimed.endpoint,
                namespace: envelope.agent_resource.namespace(),
                tenant: envelope.agent_resource.tenant(),
                agent_id: &claimed.agent_id,
            }),
        )
        .await;
        let mut settled = claimed;
        match disposition {
            Ok(Ok(FederationCapabilityDisposition::Accepted(evidence)))
                if valid_capability_evidence(&evidence)
                    && evidence.expires_at_ms > self.now_ms()? =>
            {
                settled.capability = CapabilityNegotiationState::Accepted { evidence };
                match self
                    .dependencies
                    .state
                    .compare_and_swap(key, version + 1, &self.encode(&settled)?, None)
                    .await
                    .map_err(|_| FederationTransportError::Unavailable)?
                {
                    CasResult::Ok => self.claim_import(key, settled, version + 2).await,
                    CasResult::Conflict { .. } => self.observe_record(key, expected).await,
                }
            }
            Ok(Ok(FederationCapabilityDisposition::Rejected { code })) if valid_code(&code) => {
                settled.capability = CapabilityNegotiationState::Pending;
                settled.state = DeliveryState::Rejected {
                    stage: FederationDeliveryStage::Import,
                    code,
                };
                match self
                    .dependencies
                    .state
                    .compare_and_swap(key, version + 1, &self.encode(&settled)?, None)
                    .await
                    .map_err(|_| FederationTransportError::Unavailable)?
                {
                    CasResult::Ok => Ok(Self::receipt(&settled)),
                    CasResult::Conflict { .. } => self.observe_record(key, expected).await,
                }
            }
            _ => {
                // Discovery is read-only. Clear the claim so an ordinary retry
                // can recover without invoking the import replay path.
                settled.capability = CapabilityNegotiationState::Pending;
                match self
                    .dependencies
                    .state
                    .compare_and_swap(key, version + 1, &self.encode(&settled)?, None)
                    .await
                    .map_err(|_| FederationTransportError::Unavailable)?
                {
                    CasResult::Ok => Ok(Self::receipt(&settled)),
                    CasResult::Conflict { .. } => self.observe_record(key, expected).await,
                }
            }
        }
    }

    async fn claim_import(
        &self,
        key: &StateKey,
        current: DeliveryRecord,
        version: u64,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let now_ms = self.now_ms()?;
        let envelope = current
            .envelope
            .envelope()
            .map_err(|_| FederationTransportError::Conflict)?;
        if now_ms < envelope.issued_at_ms {
            return Err(FederationTransportError::Refused);
        }
        if now_ms >= envelope.expires_at_ms {
            return if matches!(&current.state, DeliveryState::Registered) {
                self.reject_without_delivery(
                    key,
                    current,
                    version,
                    FederationDeliveryStage::Import,
                    "signed_request_expired",
                )
                .await
            } else {
                Err(FederationTransportError::Refused)
            };
        }
        let not_sent_state = match &current.state {
            DeliveryState::Registered => DeliveryState::Registered,
            DeliveryState::Importing { .. } | DeliveryState::ImportUncertain => {
                DeliveryState::ImportUncertain
            }
            _ => return Err(FederationTransportError::Conflict),
        };
        let mut claimed = current.clone();
        claimed.state = DeliveryState::Importing {
            claim_id: Uuid::new_v4(),
            claim_expires_at_ms: self.claim_deadline(now_ms),
        };
        if !matches!(
            self.dependencies
                .state
                .compare_and_swap(key, version, &self.encode(&claimed)?, None)
                .await
                .map_err(|_| FederationTransportError::Unavailable)?,
            CasResult::Ok
        ) {
            return self.observe_record(key, &current).await;
        }
        let disposition = acteon_time::timeout(
            self.dependencies.clock.as_ref(),
            self.timeout,
            self.adapter.import(FederationImportRequest {
                endpoint: &claimed.endpoint,
                envelope: &claimed.envelope,
            }),
        )
        .await;
        let state = match disposition {
            Ok(Ok(FederationImportDisposition::Accepted(receipt)))
                if receipt_matches(&claimed, &receipt) =>
            {
                DeliveryState::Imported { receipt }
            }
            Ok(Ok(FederationImportDisposition::Rejected { code })) if valid_code(&code) => {
                DeliveryState::Rejected {
                    stage: FederationDeliveryStage::Import,
                    code,
                }
            }
            Ok(Ok(FederationImportDisposition::NotSent)) => {
                self.settle(key, &current, claimed, version + 1, not_sent_state)
                    .await?;
                return Err(FederationTransportError::Unavailable);
            }
            _ => DeliveryState::ImportUncertain,
        };
        self.settle(key, &current, claimed, version + 1, state)
            .await
    }

    async fn claim_invoke(
        &self,
        key: &StateKey,
        current: DeliveryRecord,
        version: u64,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let receipt = match &current.state {
            DeliveryState::Imported { receipt }
            | DeliveryState::InvokeUncertain { receipt }
            | DeliveryState::Invoking { receipt, .. } => receipt.clone(),
            _ => return Err(FederationTransportError::Conflict),
        };
        let now_ms = self.now_ms()?;
        let invocation = current
            .invocation
            .invocation()
            .map_err(|_| FederationTransportError::Conflict)?;
        let envelope = current
            .envelope
            .envelope()
            .map_err(|_| FederationTransportError::Conflict)?;
        if now_ms < invocation.issued_at_ms {
            return Err(FederationTransportError::Refused);
        }
        if now_ms >= invocation.expires_at_ms {
            return if matches!(&current.state, DeliveryState::Imported { .. }) {
                self.reject_without_delivery(
                    key,
                    current,
                    version,
                    FederationDeliveryStage::Invoke,
                    "signed_request_expired",
                )
                .await
            } else {
                Err(FederationTransportError::Refused)
            };
        }
        let not_sent_state = match &current.state {
            DeliveryState::Imported { .. } => DeliveryState::Imported {
                receipt: receipt.clone(),
            },
            DeliveryState::Invoking { .. } | DeliveryState::InvokeUncertain { .. } => {
                DeliveryState::InvokeUncertain {
                    receipt: receipt.clone(),
                }
            }
            _ => return Err(FederationTransportError::Conflict),
        };
        let mut claimed = current.clone();
        claimed.state = DeliveryState::Invoking {
            receipt: receipt.clone(),
            claim_id: Uuid::new_v4(),
            claim_expires_at_ms: self.claim_deadline(now_ms),
        };
        if !matches!(
            self.dependencies
                .state
                .compare_and_swap(key, version, &self.encode(&claimed)?, None)
                .await
                .map_err(|_| FederationTransportError::Unavailable)?,
            CasResult::Ok
        ) {
            return self.observe_record(key, &current).await;
        }
        let disposition = acteon_time::timeout(
            self.dependencies.clock.as_ref(),
            self.timeout,
            self.adapter.invoke(FederationInvokeRequest {
                endpoint: &claimed.endpoint,
                namespace: envelope.agent_resource.namespace(),
                tenant: envelope.agent_resource.tenant(),
                agent_id: &claimed.agent_id,
                invocation: &claimed.invocation,
                message: &claimed.message,
            }),
        )
        .await;
        let state = match disposition {
            Ok(Ok(FederationInvokeDisposition::Accepted(task)))
                if task_matches(&claimed, &task) =>
            {
                DeliveryState::Accepted { receipt, task }
            }
            Ok(Ok(FederationInvokeDisposition::Rejected { code })) if valid_code(&code) => {
                DeliveryState::Rejected {
                    stage: FederationDeliveryStage::Invoke,
                    code,
                }
            }
            Ok(Ok(FederationInvokeDisposition::NotSent)) => {
                self.settle(key, &current, claimed, version + 1, not_sent_state)
                    .await?;
                return Err(FederationTransportError::Unavailable);
            }
            _ => DeliveryState::InvokeUncertain { receipt },
        };
        self.settle(key, &current, claimed, version + 1, state)
            .await
    }

    async fn settle(
        &self,
        key: &StateKey,
        expected: &DeliveryRecord,
        mut claimed: DeliveryRecord,
        claimed_version: u64,
        state: DeliveryState,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        claimed.state = state;
        match self
            .dependencies
            .state
            .compare_and_swap(key, claimed_version, &self.encode(&claimed)?, None)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::receipt(&claimed)),
            CasResult::Conflict { .. } => self.observe_record(key, expected).await,
        }
    }

    async fn reject_without_delivery(
        &self,
        key: &StateKey,
        mut current: DeliveryRecord,
        version: u64,
        stage: FederationDeliveryStage,
        code: &str,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        current.state = DeliveryState::Rejected {
            stage,
            code: code.into(),
        };
        match self
            .dependencies
            .state
            .compare_and_swap(key, version, &self.encode(&current)?, None)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::receipt(&current)),
            CasResult::Conflict { .. } => self.observe_record(key, &current).await,
        }
    }

    fn prepare(
        &self,
        intent: FederationDeliveryIntent<'_>,
    ) -> Result<DeliveryRecord, FederationTransportError> {
        if !valid_endpoint(intent.endpoint)
            || !valid_text(intent.agent_id, 120)
            || intent.message.task_id.is_some()
            || intent.message.validate().is_err()
            || intent.envelope.payload.len() > MAX_SIGNED_PAYLOAD_BYTES
            || intent.invocation.payload.len() > MAX_SIGNED_PAYLOAD_BYTES
            || !valid_signature(&intent.envelope.signature)
            || !valid_signature(&intent.invocation.signature)
            || intent.reconciliation_resources.is_empty()
            || intent.reconciliation_resources.len() > 16
            || intent
                .reconciliation_resources
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != intent.reconciliation_resources.len()
            || intent.reconciliation_resources.iter().any(|resource| {
                resource.namespace() != intent.parent.namespace()
                    || resource.tenant() != intent.parent.tenant()
            })
        {
            return Err(FederationTransportError::Invalid);
        }
        let envelope = intent
            .envelope
            .envelope()
            .map_err(|_| FederationTransportError::Invalid)?;
        let invocation = intent
            .invocation
            .invocation()
            .map_err(|_| FederationTransportError::Invalid)?;
        let envelope_digest = intent
            .envelope
            .digest()
            .map_err(|_| FederationTransportError::Invalid)?;
        if invocation.import.id != envelope.id
            || invocation.import.envelope_digest != envelope_digest
            || envelope.agent_resource.id() != intent.agent_id
            || intent.parent.principal() != &envelope.source
            || !same_message(&invocation.message, intent.message)?
        {
            return Err(FederationTransportError::Conflict);
        }
        let created_at_ms = self.now_ms()?;
        let delivery_id = delivery_id(intent.parent, intent.invocation)?;
        Ok(DeliveryRecord {
            schema: DELIVERY_SCHEMA,
            delivery_id,
            adapter_revision: self.adapter.revision().into(),
            binding_digest: self.adapter.binding_digest().into(),
            exact_replay_idempotent: self.adapter.exact_replay_idempotent(),
            parent: intent.parent.clone(),
            reconciliation_resources: intent.reconciliation_resources.to_vec(),
            endpoint: intent.endpoint.into(),
            agent_id: intent.agent_id.into(),
            envelope: intent.envelope.clone(),
            invocation: intent.invocation.clone(),
            message: intent.message.clone(),
            created_at_ms,
            capability: CapabilityNegotiationState::Pending,
            state: DeliveryState::Registered,
            reconciliations: Vec::new(),
        })
    }

    async fn observe_record(
        &self,
        key: &StateKey,
        expected: &DeliveryRecord,
    ) -> Result<FederationDeliveryReceipt, FederationTransportError> {
        let (record, _) = self
            .load_versioned(key)
            .await?
            .ok_or(FederationTransportError::Conflict)?;
        self.same_intent(&record, expected)?;
        Ok(Self::receipt(&record))
    }

    fn same_intent(
        &self,
        actual: &DeliveryRecord,
        expected: &DeliveryRecord,
    ) -> Result<(), FederationTransportError> {
        if !self.valid_record(actual) || !self.valid_record(expected) {
            return Err(FederationTransportError::Conflict);
        }
        if actual.delivery_id != expected.delivery_id
            || actual.adapter_revision != expected.adapter_revision
            || actual.binding_digest != expected.binding_digest
            || actual.exact_replay_idempotent != expected.exact_replay_idempotent
            || actual.parent != expected.parent
            || actual.reconciliation_resources != expected.reconciliation_resources
            || actual.endpoint != expected.endpoint
            || actual.agent_id != expected.agent_id
            || actual.envelope != expected.envelope
            || actual.invocation != expected.invocation
            || !same_message(&actual.message, &expected.message)?
        {
            return Err(FederationTransportError::Conflict);
        }
        Ok(())
    }

    fn valid_record(&self, record: &DeliveryRecord) -> bool {
        record.adapter_revision == self.adapter.revision()
            && record.binding_digest == self.adapter.binding_digest()
            && record.exact_replay_idempotent == self.adapter.exact_replay_idempotent()
            && valid_evidence_record(record)
    }

    fn receipt(record: &DeliveryRecord) -> FederationDeliveryReceipt {
        let status = match &record.state {
            DeliveryState::Registered => FederationDeliveryStatus::Registered,
            DeliveryState::Importing { .. } | DeliveryState::ImportUncertain => {
                FederationDeliveryStatus::ImportUncertain
            }
            DeliveryState::Imported { receipt } => FederationDeliveryStatus::Imported {
                receipt: receipt.clone(),
            },
            DeliveryState::Invoking { receipt, .. }
            | DeliveryState::InvokeUncertain { receipt } => {
                FederationDeliveryStatus::InvokeUncertain {
                    receipt: receipt.clone(),
                }
            }
            DeliveryState::Accepted { receipt, task } => FederationDeliveryStatus::Accepted {
                receipt: receipt.clone(),
                task: task.clone(),
            },
            DeliveryState::Rejected { stage, code } => FederationDeliveryStatus::Rejected {
                stage: *stage,
                code: code.clone(),
            },
            DeliveryState::Abandoned {
                stage, abandonment, ..
            } => FederationDeliveryStatus::Abandoned {
                stage: *stage,
                abandonment: abandonment.clone(),
            },
        };
        FederationDeliveryReceipt {
            delivery_id: record.delivery_id,
            status,
        }
    }

    fn key(record: &DeliveryRecord) -> StateKey {
        delivery_key(
            record.parent.namespace(),
            record.parent.tenant(),
            record.delivery_id,
        )
    }

    fn now_ms(&self) -> Result<i64, FederationTransportError> {
        let now_ms = self.dependencies.clock.now().timestamp_millis();
        if now_ms < 0 {
            return Err(FederationTransportError::Invalid);
        }
        Ok(now_ms)
    }

    fn claim_deadline(&self, now_ms: i64) -> i64 {
        i64::try_from(self.timeout.as_millis())
            .ok()
            .and_then(|timeout| now_ms.checked_add(timeout))
            .unwrap_or(i64::MAX)
    }

    fn claim_expired(&self, deadline_ms: i64) -> bool {
        self.dependencies.clock.now().timestamp_millis() >= deadline_ms
    }

    fn encode(&self, record: &DeliveryRecord) -> Result<String, FederationTransportError> {
        let raw = serde_json::to_string(record).map_err(|_| FederationTransportError::Invalid)?;
        if raw.len() > MAX_RECORD_BYTES {
            return Err(FederationTransportError::Invalid);
        }
        self.dependencies
            .encryptor
            .as_ref()
            .map_or(Ok(raw.clone()), |encryptor| {
                encryptor
                    .encrypt_str(&raw)
                    .map_err(|_| FederationTransportError::Unavailable)
            })
    }

    fn decode(&self, raw: &str) -> Result<DeliveryRecord, FederationTransportError> {
        if raw.len() > MAX_RECORD_BYTES * 2 {
            return Err(FederationTransportError::Conflict);
        }
        let plain = self.dependencies.encryptor.as_ref().map_or_else(
            || Ok(raw.to_owned()),
            |encryptor| {
                encryptor
                    .decrypt_str(raw)
                    .map_err(|_| FederationTransportError::Unavailable)
            },
        )?;
        if plain.len() > MAX_RECORD_BYTES {
            return Err(FederationTransportError::Conflict);
        }
        let record =
            serde_json::from_str(&plain).map_err(|_| FederationTransportError::Conflict)?;
        if !self.valid_record(&record) {
            return Err(FederationTransportError::Conflict);
        }
        Ok(record)
    }

    fn decode_matching(
        &self,
        raw: &str,
    ) -> Result<Option<DeliveryRecord>, FederationTransportError> {
        if raw.len() > MAX_RECORD_BYTES * 2 {
            return Err(FederationTransportError::Conflict);
        }
        let plain = self.dependencies.encryptor.as_ref().map_or_else(
            || Ok(raw.to_owned()),
            |encryptor| {
                encryptor
                    .decrypt_str(raw)
                    .map_err(|_| FederationTransportError::Unavailable)
            },
        )?;
        if plain.len() > MAX_RECORD_BYTES {
            return Err(FederationTransportError::Conflict);
        }
        let record: DeliveryRecord =
            serde_json::from_str(&plain).map_err(|_| FederationTransportError::Conflict)?;
        if record.adapter_revision != self.adapter.revision()
            || record.binding_digest != self.adapter.binding_digest()
        {
            return Ok(None);
        }
        if !self.valid_record(&record) {
            return Err(FederationTransportError::Conflict);
        }
        Ok(Some(record))
    }

    fn evidence(
        &self,
        record: &DeliveryRecord,
    ) -> Result<FederationDeliveryEvidence, FederationTransportError> {
        project_evidence(record, self.now_ms()?)
    }

    async fn load_versioned(
        &self,
        key: &StateKey,
    ) -> Result<Option<(DeliveryRecord, u64)>, FederationTransportError> {
        self.dependencies
            .state
            .get_versioned(key)
            .await
            .map_err(|_| FederationTransportError::Unavailable)?
            .map(|(raw, version)| self.decode(&raw).map(|record| (record, version)))
            .transpose()
    }
}
