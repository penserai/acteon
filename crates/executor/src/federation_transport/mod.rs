//! Durable outbound delivery for the Acteon federation protocol.
//!
//! The journal retains exact signed envelope and invocation bytes before any
//! network call. Import and invocation have separate checkpoints, so a crash
//! after a known import can continue without importing again. Ambiguous calls
//! stay explicit and are replayed only through an adapter that qualifies exact
//! requests as idempotent.

#![allow(clippy::wildcard_imports)]

mod delivery;
mod evidence;
mod reconciler;

pub use reconciler::{
    FederationDeliveryEvidenceReader, FederationDeliveryFinalityReconciler,
    FederationDeliveryReconciler,
};

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use acteon_core::{ExecutionContextReference, FederationImportReceipt, Task, TaskMessage};
use acteon_crypto::PayloadEncryptor;
use acteon_governance::{
    AuthorityStamp,
    federation::{SignedFederationEnvelope, SignedFederationInvocation},
};
use acteon_state::{CasResult, KeyKind, StateKey, StateStore};
use acteon_time::Clock;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::federation_finality::{
    FederationFinalityCorrelation, FederationFinalityVerifier, FederationPeerFinality,
    MAX_FEDERATION_FINALITY_PROOF_BYTES,
};

pub const FEDERATION_DELIVERY_KIND: &str = "federation_outbound_delivery";
// V2 added the mandatory local reconciliation-resource footprint. V3 adds the
// durable peer-capability negotiation checkpoint. V4 records the qualified
// host credential-provider revision. Older records fail closed rather than
// acquiring weaker implied authority.
const DELIVERY_SCHEMA: u32 = 4;
const MAX_RECORD_BYTES: usize = 2 * 1024 * 1024;
const MAX_ENDPOINT_BYTES: usize = 2_048;
const MAX_CODE_BYTES: usize = 1_024;
const MAX_SIGNED_PAYLOAD_BYTES: usize = 65_536;

#[derive(Debug, Clone)]
pub enum FederationImportDisposition {
    Accepted(Box<FederationImportReceipt>),
    Rejected {
        code: String,
    },
    /// The adapter proved that no import request was attempted.
    NotSent,
    Uncertain,
}

#[derive(Debug, Clone)]
pub enum FederationInvokeDisposition {
    Accepted(Box<Task>),
    Rejected {
        code: String,
    },
    /// The adapter proved that no invocation request was attempted.
    NotSent,
    Uncertain,
}

pub struct FederationImportRequest<'a> {
    pub endpoint: &'a str,
    pub envelope: &'a SignedFederationEnvelope,
}

pub struct FederationInvokeRequest<'a> {
    pub endpoint: &'a str,
    pub namespace: &'a str,
    pub tenant: &'a str,
    pub agent_id: &'a str,
    pub invocation: &'a SignedFederationInvocation,
    pub message: &'a TaskMessage,
}

pub struct FederationCapabilityRequest<'a> {
    pub endpoint: &'a str,
    pub namespace: &'a str,
    pub tenant: &'a str,
    pub agent_id: &'a str,
}

/// Sanitized result of a host-qualified peer-card verification. The signed
/// card remains at the adapter boundary; the journal retains the immutable
/// facts needed to prove which contract preceded remote effect delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationCapabilityEvidence {
    pub card_digest: String,
    pub key_id: String,
    pub issuer_epoch: u64,
    pub expires_at_ms: i64,
    pub protocol_revision: String,
    pub authentication_scheme: String,
    pub credential_revision: String,
}

#[derive(Debug, Clone)]
pub enum FederationCapabilityDisposition {
    Accepted(FederationCapabilityEvidence),
    Rejected {
        code: String,
    },
    /// No remote effect was attempted. Negotiation may be retried normally.
    Unavailable,
}

/// Host-installed adapter. Credentials, endpoint policy and protocol
/// qualification stay inside the adapter and never enter the durable record.
#[async_trait]
pub trait FederationTransportAdapter: Send + Sync {
    fn revision(&self) -> &str;
    fn binding_digest(&self) -> &str;
    /// True only when the exact signed import and invocation can be resent and
    /// the remote implementation returns the original acceptance.
    fn exact_replay_idempotent(&self) -> bool;

    /// Read and verify the destination's audience-bound capability card before
    /// any import is sent. Implementations must return `Unavailable` only when
    /// no remote effect endpoint was invoked.
    async fn negotiate(
        &self,
        request: FederationCapabilityRequest<'_>,
    ) -> Result<FederationCapabilityDisposition, FederationTransportError>;

    async fn import(
        &self,
        request: FederationImportRequest<'_>,
    ) -> Result<FederationImportDisposition, FederationTransportError>;

    async fn invoke(
        &self,
        request: FederationInvokeRequest<'_>,
    ) -> Result<FederationInvokeDisposition, FederationTransportError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FederationDeliveryStage {
    Import,
    Invoke,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum FederationDeliveryStatus {
    Registered,
    ImportUncertain,
    Imported {
        receipt: Box<FederationImportReceipt>,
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
    /// Local recovery was stopped without asserting a remote outcome.
    Abandoned {
        stage: FederationDeliveryStage,
        abandonment: FederationDeliveryAbandonment,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationDeliveryReceipt {
    pub delivery_id: Uuid,
    pub status: FederationDeliveryStatus,
}

/// Sanitized durable evidence for operator reconciliation. Signed payloads,
/// message bodies, credentials and endpoint URLs remain inside the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationDeliveryEvidence {
    pub delivery_id: Uuid,
    pub parent_execution_id: Uuid,
    pub source: acteon_core::PrincipalIdentity,
    /// Local authority footprint retained at registration. API projections do
    /// not expose it, but management must cover it for every read or mutation.
    pub reconciliation_resources: Vec<acteon_core::ResourceRef>,
    pub agent_id: String,
    pub message_id: String,
    pub trust_id: String,
    pub trust_revision: u64,
    pub key_id: String,
    pub issuer_epoch: u64,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub expired: bool,
    pub exact_replay_idempotent: bool,
    pub capability: Option<FederationCapabilityEvidence>,
    pub status: FederationDeliveryEvidenceStatus,
    /// Independently verified stage results, in protocol order. Payloads and
    /// peer task artifacts remain in the encrypted delivery journal.
    pub reconciliations: Vec<FederationDeliveryFinalityEvidence>,
}

/// Immutable operator audit attached to a locally abandoned ambiguous
/// delivery. It records no claim about whether the peer performed the effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationDeliveryAbandonment {
    pub disposition_id: Uuid,
    pub operator: acteon_core::PrincipalIdentity,
    pub authority: AuthorityStamp,
    pub reason: String,
    pub recorded_at_ms: i64,
}

/// Authenticated local acceptance of one independently verified peer result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationFinalityAcceptance {
    pub operator: acteon_core::PrincipalIdentity,
    pub authority: AuthorityStamp,
    pub accepted_at_ms: i64,
}

/// Sanitized proof metadata. The proof, receipt and task are retained inside
/// the encrypted journal and never returned by evidence-list operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationDeliveryFinalityEvidence {
    pub stage: FederationDeliveryStage,
    pub accepted: bool,
    pub source_id: String,
    pub qualification_ref: String,
    pub verifier_revision: String,
    pub proof_digest: String,
    pub acceptance: FederationFinalityAcceptance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FederationDeliveryEvidenceStatus {
    Registered,
    CapabilityNegotiating {
        claim_expires_at_ms: i64,
    },
    Importing {
        claim_expires_at_ms: i64,
    },
    ImportUncertain,
    Imported,
    Invoking {
        claim_expires_at_ms: i64,
    },
    InvokeUncertain,
    Accepted,
    Rejected {
        stage: FederationDeliveryStage,
        code: String,
    },
    Abandoned {
        stage: FederationDeliveryStage,
        abandonment: FederationDeliveryAbandonment,
    },
}

/// Exact trusted-host delivery input. The parent is correlation and local
/// lineage, not a bearer token. Callers must re-establish current source
/// authority before every `submit` or `replay_idempotent` call.
#[derive(Clone, Copy)]
pub struct FederationDeliveryIntent<'a> {
    pub parent: &'a ExecutionContextReference,
    pub reconciliation_resources: &'a [acteon_core::ResourceRef],
    pub endpoint: &'a str,
    pub agent_id: &'a str,
    pub envelope: &'a SignedFederationEnvelope,
    pub invocation: &'a SignedFederationInvocation,
    pub message: &'a TaskMessage,
}

pub struct FederationTransportDependencies {
    pub state: Arc<dyn StateStore>,
    pub clock: Arc<dyn Clock>,
    pub encryptor: Option<Arc<PayloadEncryptor>>,
}

pub struct DurableFederationTransport {
    dependencies: FederationTransportDependencies,
    adapter: Arc<dyn FederationTransportAdapter>,
    timeout: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum FederationTransportError {
    #[error("invalid outbound federation delivery")]
    Invalid,
    #[error("outbound federation delivery conflicts with durable intent")]
    Conflict,
    #[error("outbound federation delivery is not authorized for replay")]
    Refused,
    #[error("outbound federation delivery storage or adapter unavailable")]
    Unavailable,
}
