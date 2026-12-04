//! Recovery state machine shared by memory and durable sinks. Provider execution
//! is permitted only after a newly applied `StartReplay` transition. An existing
//! replay intent is uncertain, never permission to send again.

use super::DeadLetterEntry;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};

pub const MAX_PAGE_SIZE: usize = 100;
pub const RECEIPT_RETENTION: Duration = Duration::from_secs(86_400);

#[derive(Debug, thiserror::Error)]
pub enum DeadLetterRecoveryError {
    #[error("dead-letter entry not found")]
    NotFound,
    #[error("dead-letter recovery conflict: {0}")]
    Conflict(String),
    #[error("invalid dead-letter recovery request: {0}")]
    Invalid(String),
    #[error("dead-letter storage failure: {0}")]
    Storage(String),
    #[error("this dead-letter sink does not support recoverable operations")]
    Unsupported,
}

impl From<acteon_state::StateError> for DeadLetterRecoveryError {
    fn from(error: acteon_state::StateError) -> Self {
        Self::Storage(error.to_string())
    }
}
impl From<serde_json::Error> for DeadLetterRecoveryError {
    fn from(error: serde_json::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadLetterClaim {
    /// Server-generated fencing token. Do not expose through list/inspect DTOs.
    pub token: String,
    /// Authenticated principal, supplied by the server rather than request JSON.
    pub owner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DeadLetterStatus {
    Available,
    Claimed {
        claim: DeadLetterClaim,
        request_id: String,
        expires_at: SystemTime,
    },
    Replaying {
        claim: DeadLetterClaim,
        started_at: SystemTime,
    },
    Replayed {
        claim: DeadLetterClaim,
        completed_at: SystemTime,
    },
    Acknowledged {
        claim: DeadLetterClaim,
        receipt: String,
        #[serde(default)]
        resolved_by: String,
        completed_at: SystemTime,
    },
    Discarded {
        claim: DeadLetterClaim,
        reason: String,
        #[serde(default)]
        resolved_by: String,
        completed_at: SystemTime,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadLetterRecord {
    pub entry: DeadLetterEntry,
    pub status: DeadLetterStatus,
    /// Retained across acknowledgement/discard, so resolution does not erase
    /// the durable result of a replay.
    #[serde(default)]
    pub replay_outcome: Option<serde_json::Value>,
    /// Adapter-only flags: unavailable encrypted content is redacted from
    /// inspection, while the original ciphertext remains in storage.
    #[serde(skip)]
    pub payload_unavailable: bool,
    #[serde(skip)]
    pub receipt_unavailable: bool,
}

#[derive(Debug, Clone)]
pub enum DeadLetterCommand {
    /// Retrying a request ID before expiry returns the same token and deadline.
    Claim {
        request_id: String,
        owner: String,
        lease_seconds: u32,
    },
    StartReplay {
        claim: DeadLetterClaim,
    },
    CompleteReplay {
        claim: DeadLetterClaim,
        outcome: serde_json::Value,
    },
    /// A recorded external receipt or the operator's reconciliation evidence.
    Acknowledge {
        claim: DeadLetterClaim,
        receipt: String,
    },
    Discard {
        claim: DeadLetterClaim,
        reason: String,
    },
    /// Explicit operator reconciliation of an uncertain or recorded replay.
    /// The caller must authorize `resolved_by`; this never authorizes execution.
    Reconcile {
        expected_claim: DeadLetterClaim,
        resolved_by: String,
        evidence: String,
        discard: bool,
    },
}

#[derive(Debug, Clone)]
pub struct DeadLetterTransition {
    pub record: DeadLetterRecord,
    /// True only for the caller whose new transition was committed. In
    /// particular false on `StartReplay` MUST NOT trigger provider execution.
    pub applied: bool,
}

#[derive(Debug, Clone)]
pub struct DeadLetterPage {
    pub entries: Vec<DeadLetterRecord>,
    pub next_cursor: Option<String>,
    pub examined: usize,
}

pub(super) fn validate_entry(entry: &DeadLetterEntry) -> Result<(), DeadLetterRecoveryError> {
    if uuid::Uuid::parse_str(&entry.id).is_err() {
        return Err(DeadLetterRecoveryError::Invalid(
            "failure ID must be a UUID".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_page(limit: usize) -> Result<(), DeadLetterRecoveryError> {
    if !(1..=MAX_PAGE_SIZE).contains(&limit) {
        return Err(DeadLetterRecoveryError::Invalid(
            "page limit must be between 1 and 100".into(),
        ));
    }
    Ok(())
}

fn conflict() -> DeadLetterRecoveryError {
    DeadLetterRecoveryError::Conflict(
        "claim is expired, replaced or incompatible with the current state".into(),
    )
}

impl DeadLetterRecord {
    #[must_use]
    pub fn new(entry: DeadLetterEntry) -> Self {
        Self {
            entry,
            status: DeadLetterStatus::Available,
            replay_outcome: None,
            payload_unavailable: false,
            receipt_unavailable: false,
        }
    }

    #[must_use]
    pub fn resolved(&self) -> bool {
        matches!(
            self.status,
            DeadLetterStatus::Acknowledged { .. } | DeadLetterStatus::Discarded { .. }
        )
    }

    #[must_use]
    pub fn available_at(&self, now: SystemTime) -> bool {
        matches!(self.status, DeadLetterStatus::Available)
            || matches!(self.status, DeadLetterStatus::Claimed { expires_at, .. } if expires_at <= now)
    }

    /// Uncertain and recorded replays never expire automatically. Resolved
    /// receipts remain for at least a day after resolution even if the original
    /// failure's retention window has elapsed, making lost responses recoverable.
    #[must_use]
    pub fn can_expire(&self, now: SystemTime, retention: Option<Duration>) -> bool {
        let old = |at, age| now.duration_since(at).is_ok_and(|elapsed| elapsed >= age);
        match self.status {
            DeadLetterStatus::Replaying { .. } | DeadLetterStatus::Replayed { .. } => false,
            DeadLetterStatus::Acknowledged { completed_at, .. }
            | DeadLetterStatus::Discarded { completed_at, .. } => {
                old(completed_at, RECEIPT_RETENTION)
                    && retention.is_none_or(|age| old(self.entry.timestamp, age))
            }
            _ => {
                self.available_at(now)
                    && retention.is_some_and(|age| old(self.entry.timestamp, age))
            }
        }
    }

    fn owns(&self, expected: &DeadLetterClaim, now: SystemTime) -> bool {
        match &self.status {
            DeadLetterStatus::Claimed {
                claim, expires_at, ..
            } => claim == expected && *expires_at > now,
            DeadLetterStatus::Replaying { claim, .. }
            | DeadLetterStatus::Replayed { claim, .. } => claim == expected,
            _ => false,
        }
    }

    fn claim(
        &mut self,
        request_id: &str,
        owner: &str,
        lease_seconds: u32,
        now: SystemTime,
    ) -> Result<bool, DeadLetterRecoveryError> {
        if uuid::Uuid::parse_str(request_id).is_err()
            || owner.is_empty()
            || owner.len() > 1024
            || !(1..=300).contains(&lease_seconds)
        {
            return Err(DeadLetterRecoveryError::Invalid(
                "claim requires a UUID request ID, authenticated owner and 1–300 second lease"
                    .into(),
            ));
        }
        if let DeadLetterStatus::Claimed {
            claim,
            request_id: prior,
            expires_at,
        } = &self.status
            && prior == request_id
            && claim.owner == owner
        {
            return if *expires_at > now {
                Ok(false)
            } else {
                Err(conflict())
            };
        }
        if !self.available_at(now) {
            return Err(conflict());
        }
        self.status = DeadLetterStatus::Claimed {
            claim: DeadLetterClaim {
                token: uuid::Uuid::new_v4().to_string(),
                owner: owner.to_owned(),
            },
            request_id: request_id.to_owned(),
            expires_at: now
                .checked_add(Duration::from_secs(u64::from(lease_seconds)))
                .ok_or_else(conflict)?,
        };
        Ok(true)
    }

    pub(super) fn apply(
        &mut self,
        command: &DeadLetterCommand,
        now: SystemTime,
    ) -> Result<bool, DeadLetterRecoveryError> {
        let next = match command {
            DeadLetterCommand::Claim {
                request_id,
                owner,
                lease_seconds,
            } => {
                return self.claim(request_id, owner, *lease_seconds, now);
            }
            DeadLetterCommand::StartReplay { claim } => {
                if !self.owns(claim, now) {
                    return Err(conflict());
                }
                if matches!(
                    self.status,
                    DeadLetterStatus::Replaying { .. } | DeadLetterStatus::Replayed { .. }
                ) {
                    return Ok(false);
                }
                DeadLetterStatus::Replaying {
                    claim: claim.clone(),
                    started_at: now,
                }
            }
            DeadLetterCommand::CompleteReplay { claim, outcome } => {
                return self.complete_replay(claim, outcome, now);
            }
            DeadLetterCommand::Acknowledge { claim, receipt } => {
                validate_evidence(receipt)?;
                if let DeadLetterStatus::Acknowledged {
                    claim: prior,
                    receipt: recorded,
                    ..
                } = &self.status
                {
                    return if prior == claim && recorded == receipt {
                        Ok(false)
                    } else {
                        Err(conflict())
                    };
                }
                if !self.owns(claim, now) {
                    return Err(conflict());
                }
                DeadLetterStatus::Acknowledged {
                    claim: claim.clone(),
                    receipt: receipt.clone(),
                    resolved_by: claim.owner.clone(),
                    completed_at: now,
                }
            }
            DeadLetterCommand::Discard { claim, reason } => {
                validate_evidence(reason)?;
                if let DeadLetterStatus::Discarded {
                    claim: prior,
                    reason: recorded,
                    ..
                } = &self.status
                {
                    return if prior == claim && recorded == reason {
                        Ok(false)
                    } else {
                        Err(conflict())
                    };
                }
                if !self.owns(claim, now) {
                    return Err(conflict());
                }
                DeadLetterStatus::Discarded {
                    claim: claim.clone(),
                    reason: reason.clone(),
                    resolved_by: claim.owner.clone(),
                    completed_at: now,
                }
            }
            DeadLetterCommand::Reconcile {
                expected_claim,
                resolved_by,
                evidence,
                discard,
            } => {
                return self.reconcile(expected_claim, resolved_by, evidence, *discard, now);
            }
        };
        self.status = next;
        Ok(true)
    }

    fn complete_replay(
        &mut self,
        claim: &DeadLetterClaim,
        outcome: &serde_json::Value,
        now: SystemTime,
    ) -> Result<bool, DeadLetterRecoveryError> {
        // An operator may resolve an uncertain attempt while its provider call
        // is still returning. Preserve the late result without reopening the
        // entry or changing the operator's evidence and retention deadline.
        if let DeadLetterStatus::Acknowledged { claim: prior, .. }
        | DeadLetterStatus::Discarded { claim: prior, .. } = &self.status
        {
            if prior != claim {
                return Err(conflict());
            }
            if let Some(recorded) = &self.replay_outcome {
                return if recorded == outcome {
                    Ok(false)
                } else {
                    Err(conflict())
                };
            }
            self.replay_outcome = Some(outcome.clone());
            return Ok(true);
        }
        if let DeadLetterStatus::Replayed { claim: prior, .. } = &self.status {
            return if prior == claim && self.replay_outcome.as_ref() == Some(outcome) {
                Ok(false)
            } else {
                Err(conflict())
            };
        }
        if !matches!(&self.status, DeadLetterStatus::Replaying { claim: prior, .. } if prior == claim)
        {
            return Err(conflict());
        }
        self.replay_outcome = Some(outcome.clone());
        self.status = DeadLetterStatus::Replayed {
            claim: claim.clone(),
            completed_at: now,
        };
        Ok(true)
    }

    fn reconcile(
        &mut self,
        expected: &DeadLetterClaim,
        actor: &str,
        evidence: &str,
        discard: bool,
        now: SystemTime,
    ) -> Result<bool, DeadLetterRecoveryError> {
        validate_evidence(evidence)?;
        if actor.is_empty() || actor.len() > 1024 {
            return Err(DeadLetterRecoveryError::Invalid(
                "authenticated resolver required".into(),
            ));
        }
        match &self.status {
            DeadLetterStatus::Acknowledged {
                claim,
                receipt,
                resolved_by,
                ..
            } if !discard && claim == expected && receipt == evidence && resolved_by == actor => {
                return Ok(false);
            }
            DeadLetterStatus::Discarded {
                claim,
                reason,
                resolved_by,
                ..
            } if discard && claim == expected && reason == evidence && resolved_by == actor => {
                return Ok(false);
            }
            DeadLetterStatus::Replaying { claim, .. }
            | DeadLetterStatus::Replayed { claim, .. }
                if claim == expected => {}
            _ => return Err(conflict()),
        }
        self.status = if discard {
            DeadLetterStatus::Discarded {
                claim: expected.clone(),
                reason: evidence.to_owned(),
                resolved_by: actor.to_owned(),
                completed_at: now,
            }
        } else {
            DeadLetterStatus::Acknowledged {
                claim: expected.clone(),
                receipt: evidence.to_owned(),
                resolved_by: actor.to_owned(),
                completed_at: now,
            }
        };
        Ok(true)
    }
}

fn validate_evidence(value: &str) -> Result<(), DeadLetterRecoveryError> {
    if value.trim().is_empty() || value.len() > 4096 {
        return Err(DeadLetterRecoveryError::Invalid(
            "resolution evidence must contain 1–4096 bytes".into(),
        ));
    }
    Ok(())
}
