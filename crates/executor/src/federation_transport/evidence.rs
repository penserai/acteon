use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DeliveryState {
    Registered,
    Importing {
        claim_id: Uuid,
        claim_expires_at_ms: i64,
    },
    ImportUncertain,
    Imported {
        receipt: Box<FederationImportReceipt>,
    },
    Invoking {
        receipt: Box<FederationImportReceipt>,
        claim_id: Uuid,
        claim_expires_at_ms: i64,
    },
    InvokeUncertain {
        receipt: Box<FederationImportReceipt>,
    },
    Accepted {
        receipt: Box<FederationImportReceipt>,
        task: Box<Task>,
    },
    Rejected {
        stage: FederationDeliveryStage,
        code: String,
    },
    Abandoned {
        stage: FederationDeliveryStage,
        /// Retained only to prove invoke-stage lineage. The evidence projection
        /// never exposes the import receipt.
        receipt: Option<Box<FederationImportReceipt>>,
        abandonment: FederationDeliveryAbandonment,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum CapabilityNegotiationState {
    Pending,
    Negotiating {
        claim_id: Uuid,
        claim_expires_at_ms: i64,
    },
    Accepted {
        evidence: FederationCapabilityEvidence,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeliveryRecord {
    pub(super) schema: u32,
    pub(super) delivery_id: Uuid,
    pub(super) adapter_revision: String,
    pub(super) binding_digest: String,
    pub(super) exact_replay_idempotent: bool,
    pub(super) parent: ExecutionContextReference,
    pub(super) reconciliation_resources: Vec<acteon_core::ResourceRef>,
    pub(super) endpoint: String,
    pub(super) agent_id: String,
    pub(super) envelope: SignedFederationEnvelope,
    pub(super) invocation: SignedFederationInvocation,
    pub(super) message: TaskMessage,
    pub(super) created_at_ms: i64,
    pub(super) capability: CapabilityNegotiationState,
    pub(super) state: DeliveryState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) reconciliations: Vec<FederationDeliveryReconciliation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FederationDeliveryReconciliation {
    pub(super) correlation: FederationFinalityCorrelation,
    pub(super) finality: FederationPeerFinality,
    pub(super) source_id: String,
    pub(super) qualification_ref: String,
    pub(super) verifier_revision: String,
    pub(super) proof: Vec<u8>,
    pub(super) proof_digest: String,
    pub(super) acceptance: FederationFinalityAcceptance,
}

pub(super) fn decode_evidence_record(
    encryptor: Option<&Arc<PayloadEncryptor>>,
    raw: &str,
) -> Result<DeliveryRecord, FederationTransportError> {
    if raw.len() > MAX_RECORD_BYTES * 2 {
        return Err(FederationTransportError::Conflict);
    }
    let plain = encryptor.map_or_else(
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
    if !valid_evidence_record(&record) {
        return Err(FederationTransportError::Conflict);
    }
    Ok(record)
}

pub(super) fn encode_evidence_record(
    encryptor: Option<&Arc<PayloadEncryptor>>,
    record: &DeliveryRecord,
) -> Result<String, FederationTransportError> {
    let raw = serde_json::to_string(record).map_err(|_| FederationTransportError::Invalid)?;
    if raw.len() > MAX_RECORD_BYTES {
        return Err(FederationTransportError::Invalid);
    }
    encryptor.map_or(Ok(raw.clone()), |encryptor| {
        encryptor
            .encrypt_str(&raw)
            .map_err(|_| FederationTransportError::Unavailable)
    })
}

pub(super) fn delivery_key(namespace: &str, tenant: &str, delivery_id: Uuid) -> StateKey {
    StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom(FEDERATION_DELIVERY_KIND.into()),
        delivery_id.to_string(),
    )
}

pub(super) fn finality_correlation(
    record: &DeliveryRecord,
    stage: FederationDeliveryStage,
) -> Result<FederationFinalityCorrelation, FederationTransportError> {
    let envelope = record
        .envelope
        .envelope()
        .map_err(|_| FederationTransportError::Conflict)?;
    let invocation = record
        .invocation
        .invocation()
        .map_err(|_| FederationTransportError::Conflict)?;
    Ok(FederationFinalityCorrelation {
        delivery_id: record.delivery_id,
        stage,
        parent_execution_id: record.parent.execution_id(),
        source: envelope.source,
        adapter_revision: record.adapter_revision.clone(),
        binding_digest: record.binding_digest.clone(),
        envelope_digest: record
            .envelope
            .digest()
            .map_err(|_| FederationTransportError::Conflict)?,
        invocation_digest: record
            .invocation
            .digest()
            .map_err(|_| FederationTransportError::Conflict)?,
        import_id: envelope.id,
        invocation_nonce: invocation.nonce,
        agent_id: record.agent_id.clone(),
        message_id: invocation.message.message_id,
    })
}

pub(super) fn validate_peer_finality(
    record: &DeliveryRecord,
    correlation: &FederationFinalityCorrelation,
    finality: &FederationPeerFinality,
) -> Result<(), FederationTransportError> {
    if finality.stage() != correlation.stage {
        return Err(FederationTransportError::Conflict);
    }
    match finality {
        FederationPeerFinality::ImportAccepted { receipt } => receipt_matches(record, receipt)
            .then_some(())
            .ok_or(FederationTransportError::Conflict),
        FederationPeerFinality::ImportRejected { code } => valid_code(code)
            .then_some(())
            .ok_or(FederationTransportError::Invalid),
        FederationPeerFinality::InvocationAccepted { receipt, task } => {
            (receipt_matches(record, receipt) && task_matches(record, task))
                .then_some(())
                .ok_or(FederationTransportError::Conflict)
        }
        FederationPeerFinality::InvocationRejected { receipt, code } => {
            (receipt_matches(record, receipt) && valid_code(code))
                .then_some(())
                .ok_or(FederationTransportError::Conflict)
        }
    }
}

pub(super) fn apply_peer_finality(record: &mut DeliveryRecord, finality: &FederationPeerFinality) {
    record.state = match finality {
        FederationPeerFinality::ImportAccepted { receipt } => DeliveryState::Imported {
            receipt: receipt.clone(),
        },
        FederationPeerFinality::ImportRejected { code } => DeliveryState::Rejected {
            stage: FederationDeliveryStage::Import,
            code: code.clone(),
        },
        FederationPeerFinality::InvocationAccepted { receipt, task } => DeliveryState::Accepted {
            receipt: receipt.clone(),
            task: task.clone(),
        },
        FederationPeerFinality::InvocationRejected { code, .. } => DeliveryState::Rejected {
            stage: FederationDeliveryStage::Invoke,
            code: code.clone(),
        },
    };
}

pub(super) fn same_peer_finality(
    left: &FederationPeerFinality,
    right: &FederationPeerFinality,
) -> Result<bool, FederationTransportError> {
    Ok(
        serde_json::to_value(left).map_err(|_| FederationTransportError::Invalid)?
            == serde_json::to_value(right).map_err(|_| FederationTransportError::Invalid)?,
    )
}

pub(super) fn valid_finality_acceptance(acceptance: &FederationFinalityAcceptance) -> bool {
    acceptance.accepted_at_ms >= 0
        && valid_text(acceptance.operator.id(), 255)
        && valid_text(&acceptance.authority.incarnation, 120)
}

pub(super) fn valid_capability_evidence(evidence: &FederationCapabilityEvidence) -> bool {
    valid_digest(&evidence.card_digest)
        && valid_text(&evidence.key_id, 255)
        && evidence.issuer_epoch > 0
        && evidence.expires_at_ms > 0
        && valid_text(&evidence.protocol_revision, 120)
        && valid_text(&evidence.authentication_scheme, 120)
        && valid_text(&evidence.credential_revision, 120)
}

pub(super) fn valid_capability_state(record: &DeliveryRecord) -> bool {
    match &record.capability {
        CapabilityNegotiationState::Pending => matches!(
            &record.state,
            DeliveryState::Registered
                | DeliveryState::Rejected {
                    stage: FederationDeliveryStage::Import,
                    ..
                }
        ),
        CapabilityNegotiationState::Negotiating {
            claim_expires_at_ms,
            ..
        } => {
            matches!(&record.state, DeliveryState::Registered)
                && *claim_expires_at_ms >= record.created_at_ms
        }
        CapabilityNegotiationState::Accepted { evidence } => {
            valid_capability_evidence(evidence) && evidence.expires_at_ms > record.created_at_ms
        }
    }
}

pub(super) fn valid_reconciliations(record: &DeliveryRecord) -> bool {
    if record.reconciliations.len() > 2 {
        return false;
    }
    if record.reconciliations.len() == 2
        && (!matches!(
            &record.reconciliations[0].finality,
            FederationPeerFinality::ImportAccepted { .. }
        ) || record.reconciliations[1].correlation.stage != FederationDeliveryStage::Invoke)
    {
        return false;
    }
    let mut previous = None;
    for reconciliation in &record.reconciliations {
        let stage = reconciliation.correlation.stage;
        if previous.is_some_and(|previous| {
            previous == stage
                || (previous == FederationDeliveryStage::Invoke
                    && stage == FederationDeliveryStage::Import)
        }) || !valid_text(&reconciliation.source_id, 255)
            || !valid_text(&reconciliation.qualification_ref, 255)
            || !valid_text(&reconciliation.verifier_revision, 120)
            || reconciliation.proof.is_empty()
            || reconciliation.proof.len() > MAX_FEDERATION_FINALITY_PROOF_BYTES
            || !valid_digest(&reconciliation.proof_digest)
            || format!("{:x}", Sha256::digest(&reconciliation.proof)) != reconciliation.proof_digest
            || !valid_finality_acceptance(&reconciliation.acceptance)
            || reconciliation.acceptance.accepted_at_ms < record.created_at_ms
            || finality_correlation(record, stage).ok().as_ref()
                != Some(&reconciliation.correlation)
            || validate_peer_finality(
                record,
                &reconciliation.correlation,
                &reconciliation.finality,
            )
            .is_err()
        {
            return false;
        }
        previous = Some(stage);
    }
    reconciliation_state_consistent(record)
}

pub(super) fn reconciliation_state_consistent(record: &DeliveryRecord) -> bool {
    let Some(latest) = record.reconciliations.last() else {
        return true;
    };
    match (&latest.finality, &record.state) {
        (
            FederationPeerFinality::ImportAccepted { .. },
            DeliveryState::Imported { .. }
            | DeliveryState::Invoking { .. }
            | DeliveryState::InvokeUncertain { .. }
            | DeliveryState::Accepted { .. }
            | DeliveryState::Rejected {
                stage: FederationDeliveryStage::Invoke,
                ..
            }
            | DeliveryState::Abandoned {
                stage: FederationDeliveryStage::Invoke,
                ..
            },
        ) => true,
        (
            FederationPeerFinality::ImportRejected { code: expected },
            DeliveryState::Rejected {
                stage: FederationDeliveryStage::Import,
                code,
            },
        )
        | (
            FederationPeerFinality::InvocationRejected { code: expected, .. },
            DeliveryState::Rejected {
                stage: FederationDeliveryStage::Invoke,
                code,
            },
        ) => code == expected,
        (
            FederationPeerFinality::InvocationAccepted {
                receipt: expected_receipt,
                task: expected_task,
            },
            DeliveryState::Accepted { receipt, task },
        ) => {
            receipt == expected_receipt
                && serde_json::to_value(task).ok() == serde_json::to_value(expected_task).ok()
        }
        _ => false,
    }
}

pub(super) fn valid_evidence_record(record: &DeliveryRecord) -> bool {
    if record.schema != DELIVERY_SCHEMA
        || !valid_text(&record.adapter_revision, 120)
        || !valid_digest(&record.binding_digest)
        || !valid_endpoint(&record.endpoint)
        || !valid_text(&record.agent_id, 120)
        || record.created_at_ms < 0
        || record.reconciliation_resources.is_empty()
        || record.reconciliation_resources.len() > 16
        || record
            .reconciliation_resources
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != record.reconciliation_resources.len()
        || record.reconciliation_resources.iter().any(|resource| {
            resource.namespace() != record.parent.namespace()
                || resource.tenant() != record.parent.tenant()
        })
        || record.message.task_id.is_some()
        || record.message.validate().is_err()
        || record.envelope.payload.len() > MAX_SIGNED_PAYLOAD_BYTES
        || record.invocation.payload.len() > MAX_SIGNED_PAYLOAD_BYTES
        || !valid_signature(&record.envelope.signature)
        || !valid_signature(&record.invocation.signature)
        || delivery_id(&record.parent, &record.invocation).ok() != Some(record.delivery_id)
        || !valid_capability_state(record)
        || !valid_reconciliations(record)
    {
        return false;
    }
    let Ok(envelope) = record.envelope.envelope() else {
        return false;
    };
    let Ok(invocation) = record.invocation.invocation() else {
        return false;
    };
    if invocation.import.id != envelope.id
        || record.envelope.digest().ok().as_deref()
            != Some(invocation.import.envelope_digest.as_str())
        || envelope.agent_resource.id() != record.agent_id
        || record.parent.principal() != &envelope.source
        || same_message(&invocation.message, &record.message).ok() != Some(true)
    {
        return false;
    }
    match &record.state {
        DeliveryState::Registered | DeliveryState::ImportUncertain => true,
        DeliveryState::Importing {
            claim_expires_at_ms,
            ..
        } => *claim_expires_at_ms >= record.created_at_ms,
        DeliveryState::Imported { receipt } | DeliveryState::InvokeUncertain { receipt } => {
            receipt_matches(record, receipt)
        }
        DeliveryState::Invoking {
            receipt,
            claim_expires_at_ms,
            ..
        } => receipt_matches(record, receipt) && *claim_expires_at_ms >= record.created_at_ms,
        DeliveryState::Accepted { receipt, task } => {
            receipt_matches(record, receipt) && task_matches(record, task)
        }
        DeliveryState::Rejected { code, .. } => valid_code(code),
        DeliveryState::Abandoned {
            stage,
            receipt,
            abandonment,
        } => {
            valid_abandonment(abandonment)
                && abandonment.recorded_at_ms >= record.created_at_ms
                && match (stage, receipt) {
                    (FederationDeliveryStage::Import, None) => true,
                    (FederationDeliveryStage::Invoke, Some(receipt)) => {
                        receipt_matches(record, receipt)
                    }
                    _ => false,
                }
        }
    }
}

pub(super) fn project_evidence(
    record: &DeliveryRecord,
    now_ms: i64,
) -> Result<FederationDeliveryEvidence, FederationTransportError> {
    let envelope = record
        .envelope
        .envelope()
        .map_err(|_| FederationTransportError::Conflict)?;
    let invocation = record
        .invocation
        .invocation()
        .map_err(|_| FederationTransportError::Conflict)?;
    let status = if let CapabilityNegotiationState::Negotiating {
        claim_expires_at_ms,
        ..
    } = &record.capability
    {
        FederationDeliveryEvidenceStatus::CapabilityNegotiating {
            claim_expires_at_ms: *claim_expires_at_ms,
        }
    } else {
        match &record.state {
            DeliveryState::Registered => FederationDeliveryEvidenceStatus::Registered,
            DeliveryState::Importing {
                claim_expires_at_ms,
                ..
            } => FederationDeliveryEvidenceStatus::Importing {
                claim_expires_at_ms: *claim_expires_at_ms,
            },
            DeliveryState::ImportUncertain => FederationDeliveryEvidenceStatus::ImportUncertain,
            DeliveryState::Imported { .. } => FederationDeliveryEvidenceStatus::Imported,
            DeliveryState::Invoking {
                claim_expires_at_ms,
                ..
            } => FederationDeliveryEvidenceStatus::Invoking {
                claim_expires_at_ms: *claim_expires_at_ms,
            },
            DeliveryState::InvokeUncertain { .. } => {
                FederationDeliveryEvidenceStatus::InvokeUncertain
            }
            DeliveryState::Accepted { .. } => FederationDeliveryEvidenceStatus::Accepted,
            DeliveryState::Rejected { stage, code } => FederationDeliveryEvidenceStatus::Rejected {
                stage: *stage,
                code: code.clone(),
            },
            DeliveryState::Abandoned {
                stage, abandonment, ..
            } => FederationDeliveryEvidenceStatus::Abandoned {
                stage: *stage,
                abandonment: abandonment.clone(),
            },
        }
    };
    Ok(FederationDeliveryEvidence {
        delivery_id: record.delivery_id,
        parent_execution_id: record.parent.execution_id(),
        source: envelope.source,
        reconciliation_resources: record.reconciliation_resources.clone(),
        agent_id: record.agent_id.clone(),
        message_id: invocation.message.message_id,
        trust_id: envelope.trust_id,
        trust_revision: envelope.trust_revision,
        key_id: envelope.key_id,
        issuer_epoch: envelope.issuer_epoch,
        created_at_ms: record.created_at_ms,
        expires_at_ms: invocation.expires_at_ms,
        expired: now_ms >= invocation.expires_at_ms,
        exact_replay_idempotent: record.exact_replay_idempotent,
        capability: match &record.capability {
            CapabilityNegotiationState::Accepted { evidence } => Some(evidence.clone()),
            CapabilityNegotiationState::Pending
            | CapabilityNegotiationState::Negotiating { .. } => None,
        },
        status,
        reconciliations: record
            .reconciliations
            .iter()
            .map(|entry| FederationDeliveryFinalityEvidence {
                stage: entry.correlation.stage,
                accepted: entry.finality.accepted(),
                source_id: entry.source_id.clone(),
                qualification_ref: entry.qualification_ref.clone(),
                verifier_revision: entry.verifier_revision.clone(),
                proof_digest: entry.proof_digest.clone(),
                acceptance: entry.acceptance.clone(),
            })
            .collect(),
    })
}

pub(super) fn delivery_id(
    parent: &ExecutionContextReference,
    invocation: &SignedFederationInvocation,
) -> Result<Uuid, FederationTransportError> {
    let digest = invocation
        .digest()
        .map_err(|_| FederationTransportError::Invalid)?;
    Ok(Uuid::new_v5(
        &parent.execution_id(),
        format!("acteon.federation-delivery.v1\0{digest}").as_bytes(),
    ))
}

pub(super) fn receipt_matches(record: &DeliveryRecord, receipt: &FederationImportReceipt) -> bool {
    let Ok(envelope) = record.envelope.envelope() else {
        return false;
    };
    receipt.namespace == envelope.agent_resource.namespace()
        && receipt.tenant == envelope.agent_resource.tenant()
        && receipt.import_id == envelope.id
        && record.envelope.digest().ok().as_deref() == Some(receipt.envelope_digest.as_str())
        && receipt.trust_id == envelope.trust_id
        && receipt.trust_revision == envelope.trust_revision
        && receipt.issuer_domain == envelope.issuer_domain
        && receipt.source == envelope.source
        && receipt.target == envelope.target
        && receipt.agent_resource == envelope.agent_resource
        && receipt.binding_digest == envelope.binding_digest
        && receipt.skill == envelope.skill
        && receipt.expires_at_ms == envelope.expires_at_ms
        && receipt.accepted_at_ms >= 0
        && receipt.accepted_at_ms < receipt.expires_at_ms
        && !receipt.root_id.is_empty()
        && !receipt.execution_started
}

pub(super) fn task_matches(record: &DeliveryRecord, task: &Task) -> bool {
    let Ok(envelope) = record.envelope.envelope() else {
        return false;
    };
    if task.validate().is_err()
        || task.namespace != envelope.agent_resource.namespace()
        || task.tenant != envelope.agent_resource.tenant()
        || task.history.is_empty()
    {
        return false;
    }
    let mut initial = task.history[0].clone();
    initial.task_id = None;
    same_message(&initial, &record.message).ok() == Some(true)
}

pub(super) fn same_message(
    left: &TaskMessage,
    right: &TaskMessage,
) -> Result<bool, FederationTransportError> {
    Ok(
        serde_json::to_value(left).map_err(|_| FederationTransportError::Invalid)?
            == serde_json::to_value(right).map_err(|_| FederationTransportError::Invalid)?,
    )
}

pub(super) fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim() == value
        && value != "*"
        && !value.chars().any(char::is_control)
}

pub(super) fn valid_code(value: &str) -> bool {
    valid_text(value, MAX_CODE_BYTES)
}

pub(super) fn valid_abandonment(value: &FederationDeliveryAbandonment) -> bool {
    !value.disposition_id.is_nil()
        && valid_text(value.operator.id(), 255)
        && valid_text(&value.authority.incarnation, 120)
        && valid_text(&value.reason, MAX_CODE_BYTES)
        && value.recorded_at_ms >= 0
}

pub(super) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn valid_signature(value: &str) -> bool {
    value.len() == 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn valid_endpoint(value: &str) -> bool {
    if value.len() > MAX_ENDPOINT_BYTES || value.trim() != value {
        return false;
    }
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && !url.cannot_be_a_base()
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}
