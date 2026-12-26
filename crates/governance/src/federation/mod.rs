//! Explicit cross-domain trust and audience-bound delegation imports.
//!
//! The foreign signature authenticates an assertion. Local policy decides how
//! much of that assertion may be imported, and the coordinator serializes trust
//! changes and imports with local effect authority. An imported record is not a
//! bearer token: a trusted runtime must recheck it immediately before deriving
//! local execution context or registering an effect.

use std::collections::BTreeSet;

use acteon_core::{PrincipalIdentity, PrincipalKind, ResourceKind, ResourceRef, TaskMessage};
use acteon_time::Clock;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::context::AcceptedEffect;
use crate::permit::{matches_effect, valid_effects};
use crate::{
    AttemptRequest, AuthorityChange, AuthorityCoordinator, AuthorityStamp, CONTROL_BYTE_RESERVE,
    CONTROL_RECORD_RESERVE, ChangeRecord, CoordinationError, CoordinatorSnapshot, RETRIES,
    RootBudget, RootBudgetLimits, RootReservation, ScopePurpose, StartRegistration, valid_text,
};

const ENVELOPE_SCHEMA: u32 = 1;
const INVOCATION_SCHEMA: u32 = 1;
const CAPABILITY_CARD_SCHEMA: u32 = 1;
const MAX_APPROVED_SHAPES: usize = 128;
const MAX_CLOCK_BOUND_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_INVOCATION_PAYLOAD_BYTES: usize = 65_536;
const MAX_CAPABILITY_CARD_BYTES: usize = 65_536;
const MAX_CAPABILITY_ITEMS: usize = 64;

/// A destination's signed, short-lived federation contract. The signature
/// authenticates what the peer currently offers; a source still pins the
/// expected signing key and applies an exact local requirement before use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationCapabilityCard {
    pub schema_version: u32,
    pub issuer_domain: String,
    /// The one source domain allowed to consume this card.
    pub audience: String,
    pub key_id: String,
    pub issuer_epoch: u64,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub agent_resource: ResourceRef,
    pub binding_digest: String,
    pub skills: Vec<String>,
    pub protocol_revision: String,
    pub exact_replay_idempotent: bool,
    pub peer_finality: bool,
    pub authentication_schemes: Vec<String>,
}

impl FederationCapabilityCard {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        issuer_domain: impl Into<String>,
        audience: impl Into<String>,
        key_id: impl Into<String>,
        issuer_epoch: u64,
        issued_at_ms: i64,
        expires_at_ms: i64,
        agent_resource: ResourceRef,
        binding_digest: impl Into<String>,
        skills: Vec<String>,
        protocol_revision: impl Into<String>,
        exact_replay_idempotent: bool,
        peer_finality: bool,
        authentication_schemes: Vec<String>,
    ) -> Self {
        Self {
            schema_version: CAPABILITY_CARD_SCHEMA,
            issuer_domain: issuer_domain.into(),
            audience: audience.into(),
            key_id: key_id.into(),
            issuer_epoch,
            issued_at_ms,
            expires_at_ms,
            agent_resource,
            binding_digest: binding_digest.into(),
            skills,
            protocol_revision: protocol_revision.into(),
            exact_replay_idempotent,
            peer_finality,
            authentication_schemes,
        }
    }
}

/// Exact source-owned minimum for selecting a peer. It is deliberately not a
/// fallback list: a changed agent binding, protocol, skill or authentication
/// contract requires renewed operator qualification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationCapabilityRequirement {
    pub issuer_domain: String,
    pub audience: String,
    /// Reject cards issued before a reviewed peer revocation/key epoch.
    pub minimum_issuer_epoch: u64,
    pub agent_resource: ResourceRef,
    pub binding_digest: String,
    pub skill: String,
    pub protocol_revision: String,
    pub require_exact_replay: bool,
    pub require_peer_finality: bool,
    pub authentication_scheme: String,
}

impl FederationCapabilityRequirement {
    pub fn validate(&self) -> Result<(), CoordinationError> {
        valid_capability_requirement(self)
            .then_some(())
            .ok_or_else(|| CoordinationError::Invalid("federation capability requirement".into()))
    }
}

pub fn validate_federation_capability_verifying_key(
    verifying_key: &str,
) -> Result<(), CoordinationError> {
    if !digest_valid(verifying_key, 32) {
        return Err(CoordinationError::Invalid(
            "federation capability key".into(),
        ));
    }
    VerifyingKey::from_bytes(&decode_hex::<32>(verifying_key)?)
        .map(|_| ())
        .map_err(|_| CoordinationError::Invalid("federation capability key".into()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedFederationCapabilityCard {
    /// Exact UTF-8 JSON bytes signed by the destination. Verification checks
    /// these bytes before parsing and never reserializes attacker input.
    pub payload: String,
    pub signature: String,
}

impl SignedFederationCapabilityCard {
    pub fn card(&self) -> Result<FederationCapabilityCard, CoordinationError> {
        serde_json::from_str(&self.payload)
            .map_err(|_| CoordinationError::Invalid("federation capability card".into()))
    }

    pub fn digest(&self) -> Result<String, CoordinationError> {
        signed_digest(self, "federation capability card")
    }
}

/// Host-only capability-card signer. The private key cannot be serialized or
/// supplied through a public request.
pub struct FederationCapabilitySigner {
    key: SigningKey,
}

impl FederationCapabilitySigner {
    #[must_use]
    pub fn from_secret(secret: [u8; 32]) -> Self {
        Self {
            key: SigningKey::from_bytes(&secret),
        }
    }

    #[must_use]
    pub fn verifying_key_hex(&self) -> String {
        encode_hex(self.key.verifying_key().as_bytes())
    }

    pub fn sign(
        &self,
        card: &FederationCapabilityCard,
    ) -> Result<SignedFederationCapabilityCard, CoordinationError> {
        validate_capability_card_shape(card)?;
        let payload = serde_json::to_string(card)
            .map_err(|_| CoordinationError::Invalid("federation capability card".into()))?;
        if payload.len() > MAX_CAPABILITY_CARD_BYTES {
            return Err(CoordinationError::Invalid(
                "federation capability card".into(),
            ));
        }
        Ok(SignedFederationCapabilityCard {
            signature: encode_hex(&self.key.sign(payload.as_bytes()).to_bytes()),
            payload,
        })
    }
}

/// Authenticate and negotiate one peer card against a pinned key and exact
/// local requirement. A valid signature alone never selects a peer.
pub fn verify_federation_capability_card(
    signed: &SignedFederationCapabilityCard,
    expected_key_id: &str,
    verifying_key: &str,
    now_ms: i64,
    max_clock_skew_ms: i64,
    requirement: &FederationCapabilityRequirement,
) -> Result<FederationCapabilityCard, CoordinationError> {
    if signed.payload.len() > MAX_CAPABILITY_CARD_BYTES
        || !valid_text(expected_key_id)
        || !digest_valid(verifying_key, 32)
        || now_ms < 0
        || !(0..=MAX_CLOCK_BOUND_MS).contains(&max_clock_skew_ms)
        || !valid_capability_requirement(requirement)
    {
        return Err(CoordinationError::Invalid(
            "federation capability requirement".into(),
        ));
    }
    validate_federation_capability_verifying_key(verifying_key)?;
    let key = VerifyingKey::from_bytes(&decode_hex::<32>(verifying_key)?)
        .map_err(|_| CoordinationError::Invalid("federation capability key".into()))?;
    let signature = Signature::from_bytes(&decode_hex::<64>(&signed.signature)?);
    key.verify_strict(signed.payload.as_bytes(), &signature)
        .map_err(|_| CoordinationError::Restricted)?;
    let card = signed.card()?;
    validate_capability_card_shape(&card)?;
    if card.key_id != expected_key_id
        || card.issuer_domain != requirement.issuer_domain
        || card.audience != requirement.audience
        || card.issuer_epoch < requirement.minimum_issuer_epoch
        || card.agent_resource != requirement.agent_resource
        || card.binding_digest != requirement.binding_digest
        || card.protocol_revision != requirement.protocol_revision
        || !card.skills.contains(&requirement.skill)
        || (requirement.require_exact_replay && !card.exact_replay_idempotent)
        || (requirement.require_peer_finality && !card.peer_finality)
        || !card
            .authentication_schemes
            .contains(&requirement.authentication_scheme)
        || now_ms.saturating_add(max_clock_skew_ms) < card.issued_at_ms
        || now_ms >= card.expires_at_ms
    {
        return Err(CoordinationError::Restricted);
    }
    Ok(card)
}

/// Exact locally reviewed import shape. Effects may be attenuated, while actor,
/// recipient, service binding and ingress operation must match exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationGrantCeiling {
    pub source: PrincipalIdentity,
    pub target: PrincipalIdentity,
    pub agent_resource: ResourceRef,
    pub binding_digest: String,
    pub skill: String,
    pub ingress_effect: AcceptedEffect,
    pub effects: Vec<AcceptedEffect>,
    pub limits: RootBudgetLimits,
    pub max_depth: usize,
}

/// A local operator's explicit trust in one foreign signing key and bounded
/// import policy. Revocation is terminal for this trust ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationTrust {
    pub id: String,
    pub revision: u64,
    pub foreign_domain: String,
    pub local_audience: String,
    pub key_id: String,
    /// Lowercase hex Ed25519 public key. The private key never enters authority state.
    pub verifying_key: String,
    /// Reject envelopes issued from an older foreign revocation epoch.
    pub minimum_issuer_epoch: u64,
    /// Maximum age of the issuer's authority observation at local acceptance.
    pub max_revocation_staleness_ms: i64,
    /// Permitted positive clock skew when checking `issued_at_ms`.
    pub max_clock_skew_ms: i64,
    pub valid_from_ms: i64,
    pub deadline_ms: i64,
    pub approved: Vec<FederationGrantCeiling>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationTrustRecord {
    pub trust: FederationTrust,
    pub revoked: bool,
}

/// Signed, schema-closed foreign assertion. Authority is still bounded by the
/// current local trust policy at import and at every later use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationEnvelope {
    pub schema_version: u32,
    pub id: String,
    pub trust_id: String,
    pub trust_revision: u64,
    pub issuer_domain: String,
    pub audience: String,
    pub key_id: String,
    pub issuer_epoch: u64,
    pub authority_observed_at_ms: i64,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub source: PrincipalIdentity,
    pub target: PrincipalIdentity,
    pub agent_resource: ResourceRef,
    pub binding_digest: String,
    pub skill: String,
    pub ingress_effect: AcceptedEffect,
    pub effects: Vec<AcceptedEffect>,
    pub limits: RootBudgetLimits,
    pub max_depth: usize,
}

impl FederationEnvelope {
    /// Construct the only supported envelope schema. Validation also occurs at
    /// signing and import so deserialized data never bypasses bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        trust_id: impl Into<String>,
        trust_revision: u64,
        issuer_domain: impl Into<String>,
        audience: impl Into<String>,
        key_id: impl Into<String>,
        issuer_epoch: u64,
        authority_observed_at_ms: i64,
        issued_at_ms: i64,
        expires_at_ms: i64,
        source: PrincipalIdentity,
        target: PrincipalIdentity,
        agent_resource: ResourceRef,
        binding_digest: impl Into<String>,
        skill: impl Into<String>,
        ingress_effect: AcceptedEffect,
        effects: Vec<AcceptedEffect>,
        limits: RootBudgetLimits,
        max_depth: usize,
    ) -> Self {
        Self {
            schema_version: ENVELOPE_SCHEMA,
            id: id.into(),
            trust_id: trust_id.into(),
            trust_revision,
            issuer_domain: issuer_domain.into(),
            audience: audience.into(),
            key_id: key_id.into(),
            issuer_epoch,
            authority_observed_at_ms,
            issued_at_ms,
            expires_at_ms,
            source,
            target,
            agent_resource,
            binding_digest: binding_digest.into(),
            skill: skill.into(),
            ingress_effect,
            effects,
            limits,
            max_depth,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedFederationEnvelope {
    /// Exact UTF-8 JSON bytes signed by the foreign domain. Verification never
    /// reparses and reserializes before checking the signature.
    pub payload: String,
    /// Lowercase hex Ed25519 signature over `payload.as_bytes()`.
    pub signature: String,
}

impl SignedFederationEnvelope {
    pub fn envelope(&self) -> Result<FederationEnvelope, CoordinationError> {
        serde_json::from_str(&self.payload)
            .map_err(|_| CoordinationError::Invalid("federation payload".into()))
    }

    /// Stable reference digest over the exact signed envelope bytes. This is
    /// correlation data, not authority; receivers still verify the signature
    /// and current local trust before importing it.
    pub fn digest(&self) -> Result<String, CoordinationError> {
        signed_digest(self, "federation envelope")
    }
}

/// One signed foreign request to spend an admitted import on an exact A2A
/// message. The import binds the reviewed local service; the receiver derives
/// and seals its provider input independently. The nonce remains replay stable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationInvocation {
    pub schema_version: u32,
    pub nonce: String,
    pub import: FederationImportReference,
    /// Exact A2A request covered by the foreign signature. Keeping the typed
    /// message inside the signed payload avoids requiring another domain to
    /// reproduce a receiver-private provider/action digest or JSON encoding.
    pub message: TaskMessage,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

impl FederationInvocation {
    #[must_use]
    pub fn new(
        nonce: impl Into<String>,
        import: FederationImportReference,
        message: TaskMessage,
        issued_at_ms: i64,
        expires_at_ms: i64,
    ) -> Self {
        Self {
            schema_version: INVOCATION_SCHEMA,
            nonce: nonce.into(),
            import,
            message,
            issued_at_ms,
            expires_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedFederationInvocation {
    pub payload: String,
    pub signature: String,
}

impl SignedFederationInvocation {
    pub fn invocation(&self) -> Result<FederationInvocation, CoordinationError> {
        if self.payload.len() > MAX_INVOCATION_PAYLOAD_BYTES {
            return Err(CoordinationError::Invalid(
                "federation invocation payload".into(),
            ));
        }
        serde_json::from_str(&self.payload)
            .map_err(|_| CoordinationError::Invalid("federation invocation payload".into()))
    }

    /// Stable attempt identity over both exact payload bytes and signature.
    pub fn digest(&self) -> Result<String, CoordinationError> {
        signed_digest(self, "federation invocation")
    }

    /// Deterministic durable start ID for one locally governed delivery
    /// attempt. Retries spend separately but cannot change the signed input.
    pub fn attempt_id(&self, ordinal: u32) -> Result<String, CoordinationError> {
        let digest = self.digest()?;
        let mut hash = Sha256::new();
        hash.update(b"acteon.federation-attempt.v1\0");
        hash.update(digest.as_bytes());
        hash.update(ordinal.to_be_bytes());
        Ok(format!("{:x}", hash.finalize()))
    }
}

/// Export-only signer. It deliberately has no serializer and exposes no key.
pub struct FederationEnvelopeSigner {
    key: SigningKey,
}

impl FederationEnvelopeSigner {
    #[must_use]
    pub fn from_secret(secret: [u8; 32]) -> Self {
        Self {
            key: SigningKey::from_bytes(&secret),
        }
    }

    #[must_use]
    pub fn verifying_key_hex(&self) -> String {
        encode_hex(self.key.verifying_key().as_bytes())
    }

    pub fn sign(
        &self,
        envelope: &FederationEnvelope,
    ) -> Result<SignedFederationEnvelope, CoordinationError> {
        validate_envelope_shape(envelope)?;
        let payload = serde_json::to_string(&envelope)
            .map_err(|_| CoordinationError::Invalid("federation payload".into()))?;
        Ok(SignedFederationEnvelope {
            signature: encode_hex(&self.key.sign(payload.as_bytes()).to_bytes()),
            payload,
        })
    }

    pub fn sign_invocation(
        &self,
        invocation: &FederationInvocation,
    ) -> Result<SignedFederationInvocation, CoordinationError> {
        validate_invocation_shape(invocation)?;
        let payload = serde_json::to_string(invocation)
            .map_err(|_| CoordinationError::Invalid("federation invocation payload".into()))?;
        Ok(SignedFederationInvocation {
            signature: encode_hex(&self.key.sign(payload.as_bytes()).to_bytes()),
            payload,
        })
    }
}

/// Durable imported assertion. It retains the exact signed-envelope digest and
/// the local authority generation that accepted it, without storing a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationImportRecord {
    pub id: String,
    pub envelope_digest: String,
    pub trust_id: String,
    pub trust_revision: u64,
    pub issuer_domain: String,
    pub issuer_epoch: u64,
    pub source: PrincipalIdentity,
    pub target: PrincipalIdentity,
    pub agent_resource: ResourceRef,
    pub binding_digest: String,
    pub skill: String,
    pub ingress_effect: AcceptedEffect,
    pub effects: Vec<AcceptedEffect>,
    pub limits: RootBudgetLimits,
    pub max_depth: usize,
    /// Local funded root created atomically with the import.
    pub root_id: String,
    pub expires_at_ms: i64,
    pub accepted_at_ms: i64,
    pub authority: AuthorityStamp,
    /// Exact foreign evidence retained for restart verification and corruption detection.
    pub signed_envelope: SignedFederationEnvelope,
}

impl FederationImportRecord {
    /// Whether a concrete local effect stays within this imported ceiling.
    /// This is an inspection helper only; attempt registration repeats the
    /// check atomically with current trust, closures and budget accounting.
    #[must_use]
    pub fn allows_effect(&self, effect: &AcceptedEffect) -> bool {
        self.effects
            .iter()
            .any(|allowed| matches_effect(allowed, effect))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationImportReference {
    pub id: String,
    pub envelope_digest: String,
}

/// Trusted host ceiling for trust-root publication. Public requests cannot
/// construct this value through deserialization.
pub struct FederationTrustIssuanceCeiling {
    pub issuer: PrincipalIdentity,
    pub approved: Vec<FederationTrust>,
    pub valid_from_ms: i64,
    pub deadline_ms: i64,
}

impl FederationTrustIssuanceCeiling {
    /// Validate a deployment-owned trust publication ceiling before runtime
    /// installation. This establishes no authority and retains no state.
    pub fn validate(&self) -> Result<(), CoordinationError> {
        if !valid_text(self.issuer.id())
            || self.approved.is_empty()
            || self.approved.len() > MAX_APPROVED_SHAPES
            || self.approved.iter().any(|trust| !valid_trust(trust))
            || self.valid_from_ms < 0
            || self.deadline_ms <= self.valid_from_ms
            || self
                .approved
                .iter()
                .any(|trust| trust.deadline_ms > self.deadline_ms)
        {
            return Err(CoordinationError::Restricted);
        }
        Ok(())
    }
}

pub struct EvaluatedFederationTrustPublication<'a> {
    pub change_id: &'a str,
    pub trust: FederationTrust,
    pub expected_revision: u64,
    pub ceiling: &'a FederationTrustIssuanceCeiling,
    pub evaluated_authority: &'a AuthorityStamp,
    pub reason: &'a str,
    pub clock: &'a dyn Clock,
}

pub struct FederatedDelegationImport<'a> {
    pub signed: &'a SignedFederationEnvelope,
    pub expected_authority: &'a AuthorityStamp,
    pub clock: &'a dyn Clock,
}

/// One locally executed effect under a current federated import. The effect,
/// reservation and trust are checked in the same coordinator CAS as the start.
pub struct FederatedAttempt<'a> {
    pub invocation: &'a SignedFederationInvocation,
    pub effect: &'a AcceptedEffect,
    /// Digest independently computed by the trusted local adapter from the
    /// fully prepared provider input and sealed into local execution evidence.
    pub request_digest: &'a str,
    pub ordinal: u32,
    pub units: u64,
    pub expected_authority: &'a AuthorityStamp,
    pub clock: &'a dyn Clock,
}

pub(crate) struct FederationAttemptCheck<'a> {
    pub invocation: &'a SignedFederationInvocation,
    pub effect: &'a AcceptedEffect,
    pub clock: &'a dyn Clock,
}

fn digest_valid(value: &str, bytes: usize) -> bool {
    value.len() == bytes * 2
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_limits(limits: &RootBudgetLimits) -> bool {
    limits.max_units > 0 && limits.max_concurrent > 0 && limits.deadline_ms > 0
}

fn bounded_limits(value: &RootBudgetLimits, ceiling: &RootBudgetLimits) -> bool {
    valid_limits(value)
        && value.max_units <= ceiling.max_units
        && value.max_concurrent <= ceiling.max_concurrent
        && value.deadline_ms <= ceiling.deadline_ms
}

fn valid_ceiling_shape(shape: &FederationGrantCeiling) -> bool {
    valid_text(shape.source.id())
        && valid_text(shape.target.id())
        && digest_valid(&shape.binding_digest, 32)
        && valid_text(&shape.skill)
        && shape.skill.len() <= 120
        && shape.target.kind() == PrincipalKind::Agent
        && shape.agent_resource.kind() == ResourceKind::Agent
        && shape.ingress_effect.operation == "agent.invoke"
        && valid_effects(std::slice::from_ref(&shape.ingress_effect))
        && shape
            .ingress_effect
            .resources
            .contains(&shape.agent_resource)
        && valid_effects(&shape.effects)
        && shape.effects.iter().all(|effect| {
            effect
                .resources
                .iter()
                .all(|resource| shape.ingress_effect.resources.contains(resource))
        })
        && valid_limits(&shape.limits)
        && shape.max_depth > 0
}

pub(crate) fn valid_trust(trust: &FederationTrust) -> bool {
    valid_text(&trust.id)
        && trust.revision > 0
        && valid_text(&trust.foreign_domain)
        && valid_text(&trust.local_audience)
        && trust.foreign_domain != trust.local_audience
        && valid_text(&trust.key_id)
        && digest_valid(&trust.verifying_key, 32)
        && decode_hex::<32>(&trust.verifying_key)
            .ok()
            .and_then(|bytes| VerifyingKey::from_bytes(&bytes).ok())
            .is_some()
        && trust.minimum_issuer_epoch > 0
        && (1..=MAX_CLOCK_BOUND_MS).contains(&trust.max_revocation_staleness_ms)
        && (0..=MAX_CLOCK_BOUND_MS).contains(&trust.max_clock_skew_ms)
        && trust.valid_from_ms >= 0
        && trust.deadline_ms > trust.valid_from_ms
        && !trust.approved.is_empty()
        && trust.approved.len() <= MAX_APPROVED_SHAPES
        && trust.approved.iter().all(valid_ceiling_shape)
}

fn validate_capability_card_shape(
    card: &FederationCapabilityCard,
) -> Result<(), CoordinationError> {
    if card.schema_version != CAPABILITY_CARD_SCHEMA
        || ![
            card.issuer_domain.as_str(),
            card.audience.as_str(),
            card.key_id.as_str(),
            card.binding_digest.as_str(),
            card.protocol_revision.as_str(),
        ]
        .into_iter()
        .all(valid_text)
        || card.issuer_domain == card.audience
        || card.issuer_epoch == 0
        || card.issued_at_ms < 0
        || card.expires_at_ms <= card.issued_at_ms
        || card.expires_at_ms - card.issued_at_ms > MAX_CLOCK_BOUND_MS
        || card.agent_resource.kind() != ResourceKind::Agent
        || !digest_valid(&card.binding_digest, 32)
        || card.skills.is_empty()
        || card.skills.len() > MAX_CAPABILITY_ITEMS
        || !ordered_unique_tokens(&card.skills)
        || card.authentication_schemes.is_empty()
        || card.authentication_schemes.len() > MAX_CAPABILITY_ITEMS
        || !ordered_unique_tokens(&card.authentication_schemes)
    {
        return Err(CoordinationError::Invalid(
            "federation capability card".into(),
        ));
    }
    Ok(())
}

fn valid_capability_requirement(requirement: &FederationCapabilityRequirement) -> bool {
    requirement.issuer_domain != requirement.audience
        && requirement.minimum_issuer_epoch > 0
        && requirement.agent_resource.kind() == ResourceKind::Agent
        && [
            requirement.issuer_domain.as_str(),
            requirement.audience.as_str(),
            requirement.binding_digest.as_str(),
            requirement.skill.as_str(),
            requirement.protocol_revision.as_str(),
            requirement.authentication_scheme.as_str(),
        ]
        .into_iter()
        .all(valid_text)
        && digest_valid(&requirement.binding_digest, 32)
}

fn ordered_unique_tokens(values: &[String]) -> bool {
    values
        .iter()
        .all(|value| valid_text(value) && value.len() <= 120)
        && values.windows(2).all(|pair| pair[0] < pair[1])
}

fn validate_envelope_shape(envelope: &FederationEnvelope) -> Result<(), CoordinationError> {
    if envelope.schema_version != ENVELOPE_SCHEMA
        || ![
            envelope.id.as_str(),
            envelope.trust_id.as_str(),
            envelope.issuer_domain.as_str(),
            envelope.audience.as_str(),
            envelope.key_id.as_str(),
            envelope.binding_digest.as_str(),
            envelope.skill.as_str(),
        ]
        .into_iter()
        .all(valid_text)
        || !digest_valid(&envelope.binding_digest, 32)
        || envelope.trust_revision == 0
        || envelope.issuer_epoch == 0
        || envelope.authority_observed_at_ms < 0
        || envelope.issued_at_ms < envelope.authority_observed_at_ms
        || envelope.expires_at_ms <= envelope.issued_at_ms
        || envelope.limits.deadline_ms > envelope.expires_at_ms
        || !valid_effects(std::slice::from_ref(&envelope.ingress_effect))
        || !valid_effects(&envelope.effects)
        || !valid_limits(&envelope.limits)
        || envelope.max_depth == 0
    {
        return Err(CoordinationError::Invalid("federation envelope".into()));
    }
    Ok(())
}

fn validate_invocation_shape(invocation: &FederationInvocation) -> Result<(), CoordinationError> {
    if invocation.schema_version != INVOCATION_SCHEMA
        || !valid_text(&invocation.nonce)
        || !valid_text(&invocation.import.id)
        || !digest_valid(&invocation.import.envelope_digest, 32)
        || invocation.message.task_id.is_some()
        || invocation.message.validate().is_err()
        || serde_json::to_vec(invocation)
            .map_or(true, |raw| raw.len() > MAX_INVOCATION_PAYLOAD_BYTES)
        || invocation.issued_at_ms < 0
        || invocation.expires_at_ms <= invocation.issued_at_ms
    {
        return Err(CoordinationError::Invalid("federation invocation".into()));
    }
    Ok(())
}

fn envelope_digest(signed: &SignedFederationEnvelope) -> Result<String, CoordinationError> {
    signed.digest()
}

fn signed_digest<T: Serialize>(signed: &T, label: &str) -> Result<String, CoordinationError> {
    let raw = serde_json::to_vec(signed).map_err(|_| CoordinationError::Invalid(label.into()))?;
    Ok(format!("{:x}", Sha256::digest(raw)))
}

fn decode_hex<const N: usize>(value: &str) -> Result<[u8; N], CoordinationError> {
    if !digest_valid(value, N) {
        return Err(CoordinationError::Invalid(
            "federation key or signature".into(),
        ));
    }
    let mut out = [0_u8; N];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| CoordinationError::Invalid("federation key or signature".into()))?;
    }
    Ok(out)
}

fn encode_hex(value: &[u8]) -> String {
    use std::fmt::Write as _;
    value
        .iter()
        .fold(String::with_capacity(value.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn verify_signature(
    trust: &FederationTrust,
    signed: &SignedFederationEnvelope,
) -> Result<(), CoordinationError> {
    verify_signed_payload(trust, &signed.payload, &signed.signature)
}

fn verify_invocation_signature(
    trust: &FederationTrust,
    signed: &SignedFederationInvocation,
) -> Result<(), CoordinationError> {
    verify_signed_payload(trust, &signed.payload, &signed.signature)
}

fn verify_signed_payload(
    trust: &FederationTrust,
    payload: &str,
    signature: &str,
) -> Result<(), CoordinationError> {
    let key = VerifyingKey::from_bytes(&decode_hex::<32>(&trust.verifying_key)?)
        .map_err(|_| CoordinationError::Invalid("federation public key".into()))?;
    let signature = Signature::from_bytes(&decode_hex::<64>(signature)?);
    key.verify_strict(payload.as_bytes(), &signature)
        .map_err(|_| CoordinationError::Restricted)
}

fn approved_by(trust: &FederationTrust, envelope: &FederationEnvelope) -> bool {
    trust.approved.iter().any(|ceiling| {
        ceiling.source == envelope.source
            && ceiling.target == envelope.target
            && ceiling.agent_resource == envelope.agent_resource
            && ceiling.binding_digest == envelope.binding_digest
            && ceiling.skill == envelope.skill
            && matches_effect(&ceiling.ingress_effect, &envelope.ingress_effect)
            && envelope.effects.iter().all(|effect| {
                ceiling
                    .effects
                    .iter()
                    .any(|allowed| matches_effect(allowed, effect))
            })
            && bounded_limits(&envelope.limits, &ceiling.limits)
            && envelope.max_depth <= ceiling.max_depth
    })
}

fn valid_historical_acceptance(
    trust: &FederationTrust,
    envelope: &FederationEnvelope,
    accepted_at_ms: i64,
    max_active: usize,
) -> bool {
    validate_envelope_shape(envelope).is_ok()
        && envelope.trust_id == trust.id
        && envelope.trust_revision == trust.revision
        && envelope.issuer_domain == trust.foreign_domain
        && envelope.audience == trust.local_audience
        && envelope.key_id == trust.key_id
        && envelope.issuer_epoch >= trust.minimum_issuer_epoch
        && accepted_at_ms >= trust.valid_from_ms
        && accepted_at_ms < trust.deadline_ms
        && envelope.issued_at_ms <= accepted_at_ms.saturating_add(trust.max_clock_skew_ms)
        && accepted_at_ms >= envelope.authority_observed_at_ms
        && accepted_at_ms.saturating_sub(envelope.authority_observed_at_ms)
            <= trust.max_revocation_staleness_ms
        && envelope.expires_at_ms
            <= envelope
                .authority_observed_at_ms
                .saturating_add(trust.max_revocation_staleness_ms)
        && accepted_at_ms < envelope.expires_at_ms
        && envelope.limits.max_concurrent <= u64::try_from(max_active).unwrap_or(u64::MAX)
        && approved_by(trust, envelope)
}

fn authority_allowed_at_acceptance(
    events: &[&ChangeRecord],
    import: &FederationImportRecord,
) -> bool {
    let mut active_trust_revision = None;
    let mut closed_resources = BTreeSet::new();
    let mut target_revoked = false;
    for event in events
        .iter()
        .filter(|event| event.generation <= import.authority.generation)
    {
        match &event.change {
            AuthorityChange::PublishFederationTrust { trust } if trust.id == import.trust_id => {
                active_trust_revision = Some(trust.revision);
            }
            AuthorityChange::RevokeFederationTrust { trust_id, .. }
                if trust_id == &import.trust_id =>
            {
                active_trust_revision = None;
            }
            AuthorityChange::CloseResource { resource } => {
                closed_resources.insert(resource.clone());
            }
            AuthorityChange::ReopenResource { resource } => {
                closed_resources.remove(resource);
            }
            AuthorityChange::RevokeSubject { subject } if subject == import.target.id() => {
                target_revoked = true;
            }
            _ => {}
        }
    }
    active_trust_revision == Some(import.trust_revision)
        && !target_revoked
        && std::iter::once(&import.agent_resource)
            .chain(
                std::iter::once(&import.ingress_effect)
                    .chain(&import.effects)
                    .flat_map(|effect| &effect.resources),
            )
            .all(|resource| !closed_resources.contains(resource))
}

fn evaluate(
    coordinator: &AuthorityCoordinator,
    state: &CoordinatorSnapshot,
    signed: &SignedFederationEnvelope,
    now_ms: i64,
) -> Result<FederationImportRecord, CoordinationError> {
    let envelope = signed.envelope()?;
    validate_envelope_shape(&envelope)?;
    coordinator.validate_resource_scope(&envelope.agent_resource)?;
    for effect in std::iter::once(&envelope.ingress_effect).chain(&envelope.effects) {
        for resource in &effect.resources {
            coordinator.validate_resource_scope(resource)?;
        }
    }
    let record = state
        .federation_trusts
        .get(&envelope.trust_id)
        .ok_or(CoordinationError::Restricted)?;
    let trust = &record.trust;
    if state.purpose != ScopePurpose::Execution
        || record.revoked
        || envelope.trust_revision != trust.revision
        || envelope.issuer_domain != trust.foreign_domain
        || envelope.audience != trust.local_audience
        || envelope.key_id != trust.key_id
        || envelope.issuer_epoch < trust.minimum_issuer_epoch
        || now_ms < trust.valid_from_ms
        || now_ms >= trust.deadline_ms
        || envelope.issued_at_ms > now_ms.saturating_add(trust.max_clock_skew_ms)
        || now_ms < envelope.authority_observed_at_ms
        || now_ms.saturating_sub(envelope.authority_observed_at_ms)
            > trust.max_revocation_staleness_ms
        || envelope.expires_at_ms
            > envelope
                .authority_observed_at_ms
                .saturating_add(trust.max_revocation_staleness_ms)
        || now_ms >= envelope.expires_at_ms
        || envelope.limits.max_concurrent
            > u64::try_from(state.limits.max_active).unwrap_or(u64::MAX)
        || state.revoked_subjects.contains(envelope.target.id())
        || std::iter::once(&envelope.agent_resource)
            .chain(
                std::iter::once(&envelope.ingress_effect)
                    .chain(&envelope.effects)
                    .flat_map(|effect| &effect.resources),
            )
            .any(|resource| state.closed_resources.contains(resource))
        || crate::registry::mutation_pending(state, &envelope.agent_resource)
        || state
            .agent_registry
            .get(envelope.agent_resource.id())
            .is_some_and(|record| {
                let q = &record.qualification;
                record.retired
                    || q.agent != envelope.agent_resource
                    || q.target != envelope.target
                    || q.bindings.get(&envelope.skill) != Some(&envelope.binding_digest)
            })
        || !approved_by(trust, &envelope)
    {
        return Err(CoordinationError::Restricted);
    }
    verify_signature(trust, signed)?;
    Ok(FederationImportRecord {
        id: envelope.id.clone(),
        envelope_digest: envelope_digest(signed)?,
        trust_id: trust.id.clone(),
        trust_revision: trust.revision,
        issuer_domain: envelope.issuer_domain.clone(),
        issuer_epoch: envelope.issuer_epoch,
        source: envelope.source.clone(),
        target: envelope.target.clone(),
        agent_resource: envelope.agent_resource.clone(),
        binding_digest: envelope.binding_digest.clone(),
        skill: envelope.skill.clone(),
        ingress_effect: envelope.ingress_effect.clone(),
        effects: envelope.effects.clone(),
        limits: envelope.limits.clone(),
        max_depth: envelope.max_depth,
        root_id: format!("federation:{}", envelope_digest(signed)?),
        expires_at_ms: envelope.expires_at_ms,
        accepted_at_ms: now_ms,
        authority: state.stamp(),
        signed_envelope: signed.clone(),
    })
}

mod coordinator;
