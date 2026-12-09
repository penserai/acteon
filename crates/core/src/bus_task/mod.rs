//! A2A protocol native types — `Task` lifecycle, `Message`, `Part`,
//! `Artifact` (Phase 1).
//!
//! Acteon adopts A2A's eight-state task lifecycle verbatim as the
//! canonical primitive for asynchronous, externally-observable work.
//! Narrower internal enums (`ConversationState`, `ToolResultStatus`)
//! continue to govern their own domains; the Task Engine projects
//! between them at the bus boundary.
//!
//! Wire format: these structs serialize to JSON using `camelCase`
//! field names so the same value can ride straight onto an A2A
//! `JSON-RPC` 2.0 wire envelope (`messageId`, `contextId`, `taskId`,
//! etc.) — distinct from the `snake_case` convention the internal bus
//! state-store records use. The state-store representation simply
//! carries the `camelCase` shape; there's no separate "internal" Task
//! type.
//!
//! State machine:
//!
//! ```text
//!   Submitted ──▶ Working ──▶ Completed (terminal)
//!       │           │ │ │ │
//!       │           │ │ │ └──▶ InputRequired ──▶ Working
//!       │           │ │ │                    ──▶ Canceled
//!       │           │ │ │                    ──▶ Failed
//!       │           │ │ └────▶ AuthRequired  ──▶ Working
//!       │           │ │                      ──▶ Canceled
//!       │           │ │                      ──▶ Failed
//!       │           │ └──────▶ Canceled (terminal)
//!       │           └────────▶ Failed (terminal)
//!       ├──────────────────▶ Canceled (terminal)
//!       ├──────────────────▶ Rejected (terminal)
//!       └──────────────────▶ Failed (terminal)
//! ```
//!
//! Phase 1 scope: types, validation, transition rules. The Task
//! Engine that drives state transitions and persists rows lives in
//! `acteon-gateway` (Phase 2).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------
// Constants & caps
// ---------------------------------------------------------------------

/// Identifier alphabet: `[a-zA-Z0-9._-]`, 1..=120 bytes. Shared with
/// the rest of the bus so IDs land safely in URL paths, state keys,
/// and Kafka headers.
pub const MAX_ID_LEN: usize = 120;

/// Max characters in a `Part::text` field. A2A messages are
/// primarily text exchanges between agents — 256KB (~64K tokens) is
/// plenty for prose without giving a malicious caller room to
/// inflate Kafka records. Larger payloads must use `Part::url` to
/// reference an external store.
pub const MAX_PART_TEXT_BYTES: usize = 256 * 1024;

/// Max `base64` length of a `Part::raw` payload. Same 256KB cap as
/// `text`: small binaries inline (icons, thumbnails), large binaries
/// by reference via `url`. The `acteon-blob` crate was removed in an
/// earlier refactor, so external object stores (S3, GCS, etc.) are
/// the supported escape hatch.
pub const MAX_PART_RAW_BYTES: usize = 256 * 1024;

/// Max bytes for a serialized `Part::data` JSON value. Same 256KB
/// tier as `text` / `raw`.
pub const MAX_PART_DATA_BYTES: usize = 256 * 1024;

/// Max history length on a [`Task`]. A2A's `historyLength` query
/// parameter is the client-facing way to bound this on the wire; the
/// server keeps a hard ceiling so a misbehaving producer can't grow
/// the row without bound.
pub const MAX_HISTORY_LEN: usize = 1_000;

/// Max number of artifacts on a [`Task`].
pub const MAX_ARTIFACTS_LEN: usize = 256;

/// Max parts inside a single [`Message`] or [`Artifact`].
pub const MAX_PARTS_PER_CONTAINER: usize = 64;

/// Max bytes in a metadata value (single entry, serialized JSON).
pub const MAX_METADATA_VALUE_BYTES: usize = 4096;

/// Max number of `referenceTaskIds` entries on a [`Message`].
pub const MAX_REFERENCE_TASK_IDS: usize = 32;
/// Message metadata key that binds an `InputRequired` response to the exact
/// pending challenge observed by the caller.
pub const TASK_CHALLENGE_ID_METADATA_KEY: &str = "acteon.challengeId";

/// Max number of `extensions` entries on a [`Message`].
pub const MAX_MESSAGE_EXTENSIONS: usize = 32;

/// Max depth of Task → Task references the Task Engine is allowed to
/// traverse before declaring a cycle. `Task` is structurally flat
/// (references are `Vec<String>` IDs, never nested objects), so the
/// serializer is safe; the landmine is the *graph* across rows. The
/// Engine (Phase 2) reads this constant when resolving reference
/// graphs and rejects anything deeper.
pub const MAX_REFERENCE_DEPTH: usize = 5;

/// Default time-to-live for a Task sitting in a non-terminal state
/// without progress. Mirrors the `Agent.status_at()` pattern from
/// `bus_agent.rs` — staleness is *derived* on read from
/// `last_progress_at + working_ttl_ms`, so the read path remains
/// correct even if a background reaper is lagging. 30 minutes is a
/// sensible default for tasks backed by chains; tune per-task via
/// [`Task::with_working_ttl`].
pub const DEFAULT_WORKING_TTL_MS: i64 = 30 * 60 * 1_000;

/// Hard cap on `working_ttl_ms`. A never-expiring Task is a memory
/// leak waiting to happen.
pub const MAX_WORKING_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1_000; // 7d

// ---------------------------------------------------------------------
// TaskState
// ---------------------------------------------------------------------

/// A2A canonical task lifecycle. Eight states across three categories:
///
/// - **In progress** (non-terminal, non-interrupt): `Submitted`,
///   `Working`.
/// - **Interrupts** (non-terminal, awaiting external action):
///   `InputRequired`, `AuthRequired`.
/// - **Terminal**: `Completed`, `Failed`, `Canceled`, `Rejected`.
///
/// Distinguishing terminal from interrupt matters for SDK consumers
/// writing "is finished" checks — an interrupt is *not* a final state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TaskState {
    /// Successfully submitted and acknowledged by the server.
    Submitted,
    /// Actively being processed.
    Working,
    /// Finished successfully.
    Completed,
    /// Finished with error.
    Failed,
    /// Canceled before completion.
    Canceled,
    /// Needs additional input from the user/caller (interrupt).
    InputRequired,
    /// Needs authentication (interrupt).
    AuthRequired,
    /// Agent declined to process the task.
    Rejected,
}

impl TaskState {
    /// True for the four terminal states. Once reached, a task makes
    /// no further transitions.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::Failed | TaskState::Canceled | TaskState::Rejected,
        )
    }

    /// True for the two interrupt states. The task is paused awaiting
    /// an external event (user input / authentication) and may resume.
    #[must_use]
    pub fn is_interrupt(self) -> bool {
        matches!(self, TaskState::InputRequired | TaskState::AuthRequired)
    }

    /// True iff the task is still moving (non-terminal). Note that
    /// interrupt states return `true` here — they're paused, not done.
    #[must_use]
    pub fn is_in_progress(self) -> bool {
        !self.is_terminal()
    }

    /// Stable `snake_case` wire value for this state. Matches the
    /// serde representation; useful for audit records and metrics
    /// labels that need a `&'static str` without a serialization
    /// round-trip.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Submitted => "submitted",
            TaskState::Working => "working",
            TaskState::Completed => "completed",
            TaskState::Failed => "failed",
            TaskState::Canceled => "canceled",
            TaskState::InputRequired => "input_required",
            TaskState::AuthRequired => "auth_required",
            TaskState::Rejected => "rejected",
        }
    }

    /// True iff a transition from `self` to `next` is allowed.
    ///
    /// Allowed graph:
    /// - From `Submitted`: `Working`, `Canceled`, `Failed`, `Rejected`.
    /// - From `Working`: `Completed`, `Failed`, `Canceled`,
    ///   `InputRequired`, `AuthRequired`.
    /// - From `InputRequired` / `AuthRequired`: `Working`, `Canceled`,
    ///   `Failed`.
    /// - From any terminal state: nothing.
    #[must_use]
    pub fn can_transition_to(self, next: TaskState) -> bool {
        use TaskState::{
            AuthRequired, Canceled, Completed, Failed, InputRequired, Rejected, Submitted, Working,
        };
        let allowed: &[TaskState] = match self {
            Submitted => &[Working, Canceled, Failed, Rejected],
            Working => &[Completed, Failed, Canceled, InputRequired, AuthRequired],
            InputRequired | AuthRequired => &[Working, Canceled, Failed],
            Completed | Failed | Canceled | Rejected => &[],
        };
        allowed.contains(&next)
    }
}

// ---------------------------------------------------------------------
// Role
// ---------------------------------------------------------------------

/// Who sent a [`Message`]. A2A spec uses `ROLE_USER` / `ROLE_AGENT`
/// constants; we mirror the semantics with a typed enum and serialize
/// to the same wire values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum Role {
    /// External caller — the agent's counterpart.
    User,
    /// The Acteon-side agent producing output.
    Agent,
}

// ---------------------------------------------------------------------
// Part
// ---------------------------------------------------------------------

/// A single piece of content inside a [`Message`] or [`Artifact`].
///
/// Per A2A spec §4.1.6 a Part contains **exactly one** of `text`,
/// `raw` (`base64`-encoded bytes), `url` (file reference), or `data`
/// (JSON value). We model this as a struct with all-optional content
/// fields and enforce the exactly-one invariant in [`Part::validate`].
/// A tagged Rust enum would be cleaner internally but wouldn't match
/// the wire shape A2A clients expect.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Part {
    /// Inline text payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `Base64`-encoded inline bytes. Stored as `String` (the encoded
    /// form) so the type matches the wire representation directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// External URL the content can be fetched from. Either inline
    /// (`text` / `raw` / `data`) or by reference (`url`), not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Structured JSON payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<Object>))]
    pub data: Option<serde_json::Value>,
    /// Optional filename (mostly relevant for `raw`/`url` parts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// IANA media type (e.g. `text/plain`, `application/json`,
    /// `application/pdf`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub metadata: HashMap<String, serde_json::Value>,
}

impl Part {
    /// Construct a text part.
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self {
            text: Some(value.into()),
            media_type: Some("text/plain".to_string()),
            ..Default::default()
        }
    }

    /// Construct a structured-data part.
    #[must_use]
    pub fn data(value: serde_json::Value) -> Self {
        Self {
            data: Some(value),
            media_type: Some("application/json".to_string()),
            ..Default::default()
        }
    }

    /// Construct a URL-reference part.
    #[must_use]
    pub fn url(href: impl Into<String>) -> Self {
        Self {
            url: Some(href.into()),
            ..Default::default()
        }
    }

    /// Construct a raw (`base64`-encoded) bytes part.
    #[must_use]
    pub fn raw_base64(encoded: impl Into<String>) -> Self {
        Self {
            raw: Some(encoded.into()),
            ..Default::default()
        }
    }

    /// Validate the exactly-one-of invariant and bounded sizes.
    pub fn validate(&self) -> Result<(), TaskValidationError> {
        let set_count = [
            self.text.is_some(),
            self.raw.is_some(),
            self.url.is_some(),
            self.data.is_some(),
        ]
        .iter()
        .filter(|&&b| b)
        .count();

        if set_count == 0 {
            return Err(TaskValidationError::EmptyPart);
        }
        if set_count > 1 {
            return Err(TaskValidationError::AmbiguousPart);
        }

        if let Some(t) = &self.text
            && t.len() > MAX_PART_TEXT_BYTES
        {
            return Err(TaskValidationError::PartTextTooLong);
        }
        if let Some(r) = &self.raw
            && r.len() > MAX_PART_RAW_BYTES
        {
            return Err(TaskValidationError::PartRawTooLong);
        }
        if let Some(d) = &self.data {
            let encoded =
                serde_json::to_vec(d).map_err(|_| TaskValidationError::PartDataInvalid)?;
            if encoded.len() > MAX_PART_DATA_BYTES {
                return Err(TaskValidationError::PartDataTooLong);
            }
        }
        validate_metadata(&self.metadata)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Message
// ---------------------------------------------------------------------

/// A single message in a Task's history. Role-tagged with one or more
/// content [`Part`]s.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Message {
    /// Stable identifier (server- or client-generated UUID). Used for
    /// idempotency on submit; the Task Engine deduplicates by
    /// `messageId`.
    pub message_id: String,
    /// Conversation/context this message belongs to. Maps onto an
    /// Acteon `conversation_id` when the Task is backed by a chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    /// Task this message is associated with. `None` for the initial
    /// message of a `SendMessage` call before a Task has been minted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// User-side vs. agent-side authorship.
    pub role: Role,
    /// One or more content parts. Order is significant.
    pub parts: Vec<Part>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub metadata: HashMap<String, serde_json::Value>,
    /// A2A extension URIs this message participates in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// Other task IDs this message references (e.g. a follow-up that
    /// cites prior tasks). String IDs only — not nested Task objects —
    /// so there's no recursive schema for utoipa to choke on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference_task_ids: Vec<String>,
}

impl Message {
    /// Construct a minimal message with a single text part.
    #[must_use]
    pub fn text(message_id: impl Into<String>, role: Role, text: impl Into<String>) -> Self {
        Self {
            message_id: message_id.into(),
            context_id: None,
            task_id: None,
            role,
            parts: vec![Part::text(text)],
            metadata: HashMap::new(),
            extensions: Vec::new(),
            reference_task_ids: Vec::new(),
        }
    }

    /// Validate identity, bounded fields, and each part. Also
    /// rejects the simplest cycle: a message whose `taskId` appears
    /// in its own `referenceTaskIds`. Cycle detection across multiple
    /// Task rows is the Phase 2 Engine's responsibility (it walks the
    /// graph with a [`MAX_REFERENCE_DEPTH`] cap).
    pub fn validate(&self) -> Result<(), TaskValidationError> {
        self.validate_against_parent(None)
    }

    /// Like [`Message::validate`] but also rejects self-reference
    /// against an externally-supplied parent task ID. Used by
    /// [`Task::validate`] so a message that lives inside Task `T`
    /// can't list `T` in `referenceTaskIds` (the trivial 1-hop
    /// cycle).
    pub fn validate_in_task(&self, parent_task_id: &str) -> Result<(), TaskValidationError> {
        self.validate_against_parent(Some(parent_task_id))
    }

    fn validate_against_parent(
        &self,
        parent_task_id: Option<&str>,
    ) -> Result<(), TaskValidationError> {
        validate_id("messageId", &self.message_id)?;
        if let Some(c) = &self.context_id {
            validate_id("contextId", c)?;
        }
        if let Some(t) = &self.task_id {
            validate_id("taskId", t)?;
        }
        if self.parts.is_empty() {
            return Err(TaskValidationError::MessageHasNoParts);
        }
        if self.parts.len() > MAX_PARTS_PER_CONTAINER {
            return Err(TaskValidationError::TooManyParts);
        }
        for p in &self.parts {
            p.validate()?;
        }
        if self.reference_task_ids.len() > MAX_REFERENCE_TASK_IDS {
            return Err(TaskValidationError::TooManyReferenceTaskIds);
        }
        for r in &self.reference_task_ids {
            validate_id("referenceTaskIds", r)?;
        }
        // Trivial 1-hop cycle: message's own task references itself.
        // The Phase 2 Engine does multi-hop detection.
        let self_id = parent_task_id.or(self.task_id.as_deref());
        if let Some(sid) = self_id
            && self.reference_task_ids.iter().any(|r| r == sid)
        {
            return Err(TaskValidationError::SelfReferenceTaskId(sid.to_string()));
        }
        if self.extensions.len() > MAX_MESSAGE_EXTENSIONS {
            return Err(TaskValidationError::TooManyExtensions);
        }
        validate_metadata(&self.metadata)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Artifact
// ---------------------------------------------------------------------

/// A discrete output produced by the agent. Per A2A spec §4.1.1 an
/// Artifact is the *resolved* content — identity, name, parts.
///
/// The per-delivery semantics (replace-vs-append, terminal marker,
/// chunk sequencing) live on
/// [`crate::bus_stream::TaskArtifactUpdateEvent`], which is the
/// envelope that streams Artifacts in chunks. The Phase 2 Task
/// Engine consumes those events, applies the append/replace
/// directive against the Task's stored artifact list, and enforces
/// race-safety invariants (`chunkIndex` ordering, `totalChunks`
/// completeness).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Artifact {
    /// Stable identifier within the parent [`Task`]. Used to stitch
    /// streamed chunks back together.
    pub artifact_id: String,
    /// Optional human-readable name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Content parts. For a single-shot artifact this is the full
    /// content; for a chunk delivery, this is the slice carried by
    /// that one event.
    pub parts: Vec<Part>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub metadata: HashMap<String, serde_json::Value>,
}

impl Artifact {
    /// Construct an artifact with one or more parts.
    #[must_use]
    pub fn new(artifact_id: impl Into<String>, parts: Vec<Part>) -> Self {
        Self {
            artifact_id: artifact_id.into(),
            name: None,
            description: None,
            parts,
            metadata: HashMap::new(),
        }
    }

    /// Validate identity and bounded fields.
    pub fn validate(&self) -> Result<(), TaskValidationError> {
        validate_id("artifactId", &self.artifact_id)?;
        if self.parts.is_empty() {
            return Err(TaskValidationError::ArtifactHasNoParts);
        }
        if self.parts.len() > MAX_PARTS_PER_CONTAINER {
            return Err(TaskValidationError::TooManyParts);
        }
        for p in &self.parts {
            p.validate()?;
        }
        validate_metadata(&self.metadata)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------
// ArtifactStream
// ---------------------------------------------------------------------

/// Acteon-side per-artifact streaming bookkeeping for the
/// artifact-stream gatekeeper. One entry per `artifactId` that has
/// received a sequenced or terminal
/// [`crate::bus_stream::TaskArtifactUpdateEvent`].
///
/// Not part of the A2A wire `Artifact` — it lives on the [`Task`] so
/// the gatekeeper's cross-delivery checks commit atomically with the
/// artifact upsert under the engine's compare-and-swap.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ArtifactStream {
    /// Index of the most recently applied sequenced chunk; `None`
    /// before the first chunk carrying a `chunkIndex`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_chunk_index: Option<i64>,
    /// True once a `last_chunk = true` envelope has been applied —
    /// the stream is closed and further updates are rejected.
    #[serde(default)]
    pub closed: bool,
}

// ---------------------------------------------------------------------
// TaskStatus
// ---------------------------------------------------------------------

/// The lifecycle pin for a [`Task`] — current state, the message that
/// drove the most recent transition (if any), and a timestamp.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskStatus {
    /// Current state.
    pub state: TaskState,
    /// Most recent message attached to the status (e.g. the error
    /// message on `Failed`, the prompt on `InputRequired`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    /// Timestamp of the last state transition.
    pub timestamp: DateTime<Utc>,
}

impl TaskStatus {
    /// Construct a status pin for the given state at the given time.
    #[must_use]
    pub fn new(state: TaskState, timestamp: DateTime<Utc>) -> Self {
        Self {
            state,
            message: None,
            timestamp,
        }
    }

    /// Validate the attached message, if any.
    pub fn validate(&self) -> Result<(), TaskValidationError> {
        if let Some(m) = &self.message {
            m.validate()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Task
// ---------------------------------------------------------------------

/// An A2A task — the canonical unit of asynchronous work observable
/// to external callers. Lives at `KeyKind::A2aTask` (added in Phase 2)
/// keyed by `(namespace, tenant, task_id)`.
///
/// Staleness: a Task that sits in a non-terminal state without
/// progress is a zombie. [`Task::is_stale_at`] derives staleness from
/// `last_progress_at + working_ttl_ms` on read; the Phase 2 reaper
/// transitions stale tasks to `Failed`. `last_progress_at` is
/// bumped on every mutating operation
/// ([`Task::transition_to`], [`Task::append_history`],
/// [`Task::upsert_artifact`]) and on explicit
/// [`Task::record_progress`] heartbeats.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Task {
    /// Stable task identifier.
    pub id: String,
    /// Conversation/context this task is associated with. Optional in
    /// the A2A spec; populated when the task is bound to a
    /// conversation (which is the default for chain-backed tasks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    /// Current lifecycle pin.
    pub status: TaskStatus,
    /// Outputs produced so far. May be empty until the task reaches a
    /// terminal state (or earlier for streamed tasks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    /// Message history (capped at [`MAX_HISTORY_LEN`]; A2A's
    /// `historyLength` query parameter trims this on read).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<Message>,
    /// Free-form task metadata.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub metadata: HashMap<String, serde_json::Value>,
    // --- Acteon-side fields (not in A2A spec) ---
    /// Namespace owning the task.
    pub namespace: String,
    /// Tenant owning the task.
    pub tenant: String,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
    /// Last mutation timestamp.
    pub updated_at: DateTime<Utc>,
    /// Last time the task observed *forward progress* (state
    /// transition, history append, artifact update, explicit
    /// heartbeat). Distinct from `updated_at` so that purely
    /// administrative writes (e.g. metadata-only mutations from an
    /// operator) don't reset the staleness clock.
    #[serde(default)]
    pub last_progress_at: Option<DateTime<Utc>>,
    /// Time-to-live in milliseconds for non-terminal states without
    /// progress. Once `now > last_progress_at + working_ttl_ms`, the
    /// task is considered stale ([`Task::is_stale_at`] returns `true`)
    /// and the Phase 2 reaper will transition it to `Failed`.
    #[serde(default = "default_working_ttl_ms")]
    pub working_ttl_ms: i64,
    /// If the task is paused awaiting a human (state is
    /// `AuthRequired` or `InputRequired`), the ID of the
    /// `BusApproval` row gating resumption. Exactly one approval row
    /// represents the pause regardless of which interrupt flavor —
    /// the Phase 2 `BusApproval` will carry a `kind: PauseKind`
    /// (`OperatorApproval` / `UserAuth` / `UserInput`) so the audit
    /// trail has a single source of truth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval_id: Option<String>,
    /// If this task is backed by an Acteon Chain execution, the
    /// chain's id. Set by the A2A↔Chain bridge
    /// (`TaskEngine::link_to_chain`); chain status transitions then
    /// project onto this task via the bridge's `advance_chain` /
    /// `cancel_chain` hooks. The matching `ChainState.task_id`
    /// closes the loop so the chain side can find the linked Task
    /// without a reverse index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_id: Option<String>,
    /// Acteon-side: per-artifact streaming state for the
    /// artifact-stream gatekeeper, keyed by `artifactId`. Empty for
    /// tasks with no streamed artifacts. See [`ArtifactStream`].
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub artifact_streams: HashMap<String, ArtifactStream>,
}

fn default_working_ttl_ms() -> i64 {
    DEFAULT_WORKING_TTL_MS
}

impl Task {
    /// Construct a fresh task in the `Submitted` state.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        namespace: impl Into<String>,
        tenant: impl Into<String>,
    ) -> Self {
        Self::new_at(id, namespace, tenant, Utc::now())
    }

    /// Construct a fresh task at an explicit time.
    #[must_use]
    pub fn new_at(
        id: impl Into<String>,
        namespace: impl Into<String>,
        tenant: impl Into<String>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id: id.into(),
            context_id: None,
            status: TaskStatus::new(TaskState::Submitted, now),
            artifacts: Vec::new(),
            history: Vec::new(),
            metadata: HashMap::new(),
            namespace: namespace.into(),
            tenant: tenant.into(),
            created_at: now,
            updated_at: now,
            last_progress_at: Some(now),
            working_ttl_ms: DEFAULT_WORKING_TTL_MS,
            pending_approval_id: None,
            chain_id: None,
            artifact_streams: HashMap::new(),
        }
    }

    /// Builder helper: set a custom `working_ttl_ms` (validated).
    pub fn with_working_ttl(mut self, ttl_ms: i64) -> Result<Self, TaskValidationError> {
        validate_working_ttl(ttl_ms)?;
        self.working_ttl_ms = ttl_ms;
        Ok(self)
    }

    /// Apply a state transition, capturing the driving message. Rejects
    /// illegal transitions explicitly so the API can surface a 409
    /// rather than silently dropping the change. Bumps
    /// `last_progress_at` since a state change is forward progress.
    pub fn transition_to(
        &mut self,
        next: TaskState,
        message: Option<Message>,
    ) -> Result<(), TaskValidationError> {
        self.transition_to_at(next, message, Utc::now())
    }

    /// Like [`Self::transition_to`], using an explicit time.
    pub fn transition_to_at(
        &mut self,
        next: TaskState,
        message: Option<Message>,
        now: DateTime<Utc>,
    ) -> Result<(), TaskValidationError> {
        if !self.status.state.can_transition_to(next) {
            return Err(TaskValidationError::IllegalTransition {
                from: self.status.state,
                to: next,
            });
        }
        if let Some(m) = &message {
            m.validate()?;
        }
        self.status = TaskStatus {
            state: next,
            message,
            timestamp: now,
        };
        self.updated_at = now;
        self.last_progress_at = Some(now);
        // A pending approval only describes an interrupt state. Resuming or
        // terminating the task makes that challenge ineligible immediately.
        if !matches!(next, TaskState::AuthRequired | TaskState::InputRequired) {
            self.pending_approval_id = None;
        }
        Ok(())
    }

    /// Append a message to the history, enforcing the cap. Counts as
    /// forward progress.
    pub fn append_history(&mut self, message: Message) -> Result<(), TaskValidationError> {
        self.append_history_at(message, Utc::now())
    }

    /// Like [`Self::append_history`], using an explicit time.
    pub fn append_history_at(
        &mut self,
        message: Message,
        now: DateTime<Utc>,
    ) -> Result<(), TaskValidationError> {
        if self.history.len() >= MAX_HISTORY_LEN {
            return Err(TaskValidationError::HistoryFull);
        }
        message.validate()?;
        self.history.push(message);
        self.updated_at = now;
        self.last_progress_at = Some(now);
        Ok(())
    }

    /// Append (or replace) an artifact, mirroring A2A
    /// `TaskArtifactUpdateEvent` semantics:
    ///
    /// - `append = true`: if an artifact with the same `artifactId`
    ///   already exists, append the new artifact's `parts` to the
    ///   existing one (preserves name/description/metadata of the
    ///   existing artifact). If no existing entry, the call is
    ///   treated as a first insertion.
    /// - `append = false`: insert if new, replace if an existing
    ///   artifact with the same id is present.
    ///
    /// Counts as forward progress.
    pub fn upsert_artifact(
        &mut self,
        artifact: Artifact,
        append: bool,
    ) -> Result<(), TaskValidationError> {
        self.upsert_artifact_at(artifact, append, Utc::now())
    }

    /// Like [`Self::upsert_artifact`], using an explicit time.
    pub fn upsert_artifact_at(
        &mut self,
        artifact: Artifact,
        append: bool,
        now: DateTime<Utc>,
    ) -> Result<(), TaskValidationError> {
        artifact.validate()?;
        match self
            .artifacts
            .iter_mut()
            .find(|a| a.artifact_id == artifact.artifact_id)
        {
            Some(existing) if append => {
                existing.parts.extend(artifact.parts);
                if existing.parts.len() > MAX_PARTS_PER_CONTAINER {
                    return Err(TaskValidationError::TooManyParts);
                }
            }
            Some(existing) => {
                *existing = artifact;
            }
            None => {
                if self.artifacts.len() >= MAX_ARTIFACTS_LEN {
                    return Err(TaskValidationError::TooManyArtifacts);
                }
                self.artifacts.push(artifact);
            }
        }
        self.updated_at = now;
        self.last_progress_at = Some(now);
        Ok(())
    }

    /// Apply a streamed artifact-update event, enforcing the
    /// cross-delivery gatekeeper invariants the per-event
    /// [`crate::bus_stream::TaskArtifactUpdateEvent::validate`] cannot
    /// see:
    ///
    /// - **No updates after close** — once a `last_chunk = true`
    ///   envelope is applied for an `artifactId`, any further update
    ///   for that id is rejected
    ///   ([`TaskValidationError::ArtifactStreamClosed`]).
    /// - **In-order chunks** — a sequenced chunk's `chunkIndex` must
    ///   be exactly one past the previous chunk's (`0` for the
    ///   first). The `append`-vs-replace directive already assumes
    ///   in-order delivery; this turns a gap or reorder into an
    ///   explicit error rather than silent corruption
    ///   ([`TaskValidationError::ArtifactChunkOutOfOrder`]).
    /// - **Completeness on close** — a closing chunk that asserts
    ///   `totalChunks` must itself be the final index
    ///   (`chunkIndex == totalChunks - 1`), i.e. every index in
    ///   `0..totalChunks` was observed
    ///   ([`TaskValidationError::ArtifactStreamIncomplete`]).
    ///
    /// Per-artifact stream state lives in [`Task::artifact_streams`].
    /// The event is assumed already structurally validated by the
    /// caller (the Task Engine validates before its CAS loop). On a
    /// clean apply this delegates to [`Task::upsert_artifact`].
    pub fn apply_artifact_event(
        &mut self,
        event: &crate::bus_stream::TaskArtifactUpdateEvent,
    ) -> Result<(), TaskValidationError> {
        self.apply_artifact_event_at(event, Utc::now())
    }

    /// Like [`Self::apply_artifact_event`], using an explicit time.
    pub fn apply_artifact_event_at(
        &mut self,
        event: &crate::bus_stream::TaskArtifactUpdateEvent,
        now: DateTime<Utc>,
    ) -> Result<(), TaskValidationError> {
        let artifact_id = &event.artifact.artifact_id;
        let (closed, expected_index) = match self.artifact_streams.get(artifact_id) {
            Some(s) => (s.closed, s.last_chunk_index.map_or(0, |last| last + 1)),
            None => (false, 0),
        };
        if closed {
            return Err(TaskValidationError::ArtifactStreamClosed(
                artifact_id.clone(),
            ));
        }
        if let Some(index) = event.chunk_index
            && index != expected_index
        {
            return Err(TaskValidationError::ArtifactChunkOutOfOrder {
                artifact_id: artifact_id.clone(),
                expected: expected_index,
                got: index,
            });
        }
        if event.last_chunk
            && let (Some(total), Some(index)) = (event.total_chunks, event.chunk_index)
            && index + 1 != total
        {
            return Err(TaskValidationError::ArtifactStreamIncomplete {
                artifact_id: artifact_id.clone(),
                seen: index + 1,
                total,
            });
        }
        // Apply the artifact content first — `upsert_artifact` is the
        // only fallible step left, so stream state advances only once
        // the content has actually landed.
        self.upsert_artifact_at(event.artifact.clone(), event.append, now)?;
        let stream = self
            .artifact_streams
            .entry(event.artifact.artifact_id.clone())
            .or_default();
        if let Some(index) = event.chunk_index {
            stream.last_chunk_index = Some(index);
        }
        if event.last_chunk {
            stream.closed = true;
        }
        Ok(())
    }

    /// Record an explicit heartbeat — the task is alive and working
    /// even if no state/history/artifact change has happened. Producers
    /// driving long-running work without intermediate output should
    /// call this periodically so the staleness reaper doesn't reap
    /// them.
    pub fn record_progress(&mut self) {
        self.record_progress_at(Utc::now());
    }

    /// Record a heartbeat at an explicit time.
    pub fn record_progress_at(&mut self, now: DateTime<Utc>) {
        self.last_progress_at = Some(now);
    }

    /// Mark the task as paused awaiting a human (either `AuthRequired`
    /// or `InputRequired`), with the gating approval ID stamped. The
    /// caller is responsible for calling [`Task::transition_to`] to
    /// the appropriate interrupt state separately — this method only
    /// records the approval link.
    pub fn set_pending_approval(&mut self, approval_id: impl Into<String>) {
        self.pending_approval_id = Some(approval_id.into());
    }

    /// Derive staleness from `last_progress_at + working_ttl_ms`.
    /// Terminal tasks are never stale (they're done, not zombies).
    /// Tasks without a recorded progress timestamp use `created_at`
    /// as the baseline.
    #[must_use]
    pub fn is_stale_at(&self, now: DateTime<Utc>) -> bool {
        if self.status.state.is_terminal() {
            return false;
        }
        let baseline = self.last_progress_at.unwrap_or(self.created_at);
        let age_ms = (now - baseline).num_milliseconds();
        age_ms > self.working_ttl_ms
    }

    /// Convenience: [`Self::is_stale_at`] using `Utc::now()`.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        self.is_stale_at(Utc::now())
    }

    /// Validate identity, status, and all contained messages/artifacts.
    pub fn validate(&self) -> Result<(), TaskValidationError> {
        validate_id("id", &self.id)?;
        validate_fragment("namespace", &self.namespace)?;
        validate_fragment("tenant", &self.tenant)?;
        if let Some(c) = &self.context_id {
            validate_id("contextId", c)?;
        }
        if let Some(a) = &self.pending_approval_id {
            validate_id("pendingApprovalId", a)?;
        }
        validate_working_ttl(self.working_ttl_ms)?;
        self.status.validate()?;
        if self.history.len() > MAX_HISTORY_LEN {
            return Err(TaskValidationError::HistoryFull);
        }
        for m in &self.history {
            m.validate_in_task(&self.id)?;
        }
        if self.artifacts.len() > MAX_ARTIFACTS_LEN {
            return Err(TaskValidationError::TooManyArtifacts);
        }
        for a in &self.artifacts {
            a.validate()?;
        }
        validate_metadata(&self.metadata)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Validation helpers & errors
// ---------------------------------------------------------------------

fn validate_id(field: &'static str, s: &str) -> Result<(), TaskValidationError> {
    if s.is_empty() {
        return Err(TaskValidationError::EmptyId(field));
    }
    if s.len() > MAX_ID_LEN {
        return Err(TaskValidationError::IdTooLong(field));
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(TaskValidationError::InvalidIdChar {
            field,
            value: s.to_string(),
        });
    }
    Ok(())
}

fn validate_fragment(field: &'static str, s: &str) -> Result<(), TaskValidationError> {
    if s.is_empty() {
        return Err(TaskValidationError::EmptyFragment(field));
    }
    if s.len() > 80 {
        return Err(TaskValidationError::FragmentTooLong(field));
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(TaskValidationError::InvalidFragmentChar {
            field,
            value: s.to_string(),
        });
    }
    Ok(())
}

fn validate_metadata(map: &HashMap<String, serde_json::Value>) -> Result<(), TaskValidationError> {
    for (k, v) in map {
        if k.is_empty() {
            return Err(TaskValidationError::EmptyMetadataKey);
        }
        let encoded = serde_json::to_vec(v).map_err(|_| TaskValidationError::MetadataInvalid)?;
        if encoded.len() > MAX_METADATA_VALUE_BYTES {
            return Err(TaskValidationError::MetadataValueTooLong { key: k.clone() });
        }
    }
    Ok(())
}

fn validate_working_ttl(ttl_ms: i64) -> Result<(), TaskValidationError> {
    if ttl_ms <= 0 {
        return Err(TaskValidationError::WorkingTtlNonPositive(ttl_ms));
    }
    if ttl_ms > MAX_WORKING_TTL_MS {
        return Err(TaskValidationError::WorkingTtlTooLong(ttl_ms));
    }
    Ok(())
}

/// Validation failures across the A2A task model.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TaskValidationError {
    #[error("task does not match its expected identity")]
    IdentityMismatch,
    #[error("{0} must not be empty")]
    EmptyId(&'static str),
    #[error("{0} exceeds 120 characters")]
    IdTooLong(&'static str),
    #[error("{field} '{value}' contains characters outside [a-zA-Z0-9._-]")]
    InvalidIdChar { field: &'static str, value: String },
    #[error("{0} must not be empty")]
    EmptyFragment(&'static str),
    #[error("{0} exceeds 80 characters")]
    FragmentTooLong(&'static str),
    #[error("{field} '{value}' contains characters outside [a-zA-Z0-9_-]")]
    InvalidFragmentChar { field: &'static str, value: String },
    #[error("part must set exactly one of text/raw/url/data; none were set")]
    EmptyPart,
    #[error("part must set exactly one of text/raw/url/data; multiple were set")]
    AmbiguousPart,
    #[error("part text exceeds the {MAX_PART_TEXT_BYTES}-byte cap")]
    PartTextTooLong,
    #[error("part raw exceeds the {MAX_PART_RAW_BYTES}-byte cap")]
    PartRawTooLong,
    #[error("part data exceeds the {MAX_PART_DATA_BYTES}-byte cap")]
    PartDataTooLong,
    #[error("part data is not serializable JSON")]
    PartDataInvalid,
    #[error("message must contain at least one part")]
    MessageHasNoParts,
    #[error("artifact must contain at least one part")]
    ArtifactHasNoParts,
    #[error("container exceeds the {MAX_PARTS_PER_CONTAINER}-part cap")]
    TooManyParts,
    #[error("task history exceeds the {MAX_HISTORY_LEN}-message cap")]
    HistoryFull,
    #[error("task artifacts exceed the {MAX_ARTIFACTS_LEN}-entry cap")]
    TooManyArtifacts,
    #[error("message references exceed the {MAX_REFERENCE_TASK_IDS}-id cap")]
    TooManyReferenceTaskIds,
    #[error("message extensions exceed the {MAX_MESSAGE_EXTENSIONS}-entry cap")]
    TooManyExtensions,
    #[error("metadata key must not be empty")]
    EmptyMetadataKey,
    #[error("metadata value for key '{key}' exceeds the {MAX_METADATA_VALUE_BYTES}-byte cap")]
    MetadataValueTooLong { key: String },
    #[error("metadata value is not serializable JSON")]
    MetadataInvalid,
    #[error("illegal transition from {from:?} to {to:?}")]
    IllegalTransition { from: TaskState, to: TaskState },
    #[error("message taskId '{0}' must not appear in its own referenceTaskIds (self-cycle)")]
    SelfReferenceTaskId(String),
    #[error("workingTtlMs must be > 0 (got {0})")]
    WorkingTtlNonPositive(i64),
    #[error("workingTtlMs {0} exceeds the {MAX_WORKING_TTL_MS}ms cap")]
    WorkingTtlTooLong(i64),
    // Used by `crate::bus_stream::TaskArtifactUpdateEvent`. Kept in
    // this error type so the Engine can match on a single error
    // surface across task and event validation.
    #[error("chunkIndex must be non-negative (got {0})")]
    NegativeChunkIndex(i64),
    #[error("totalChunks must be positive (got {0})")]
    InvalidTotalChunks(i64),
    #[error("chunkIndex {index} is outside the asserted totalChunks range (0..{total})")]
    ChunkIndexOutOfRange { index: i64, total: i64 },
    #[error("append=true on chunk 0 would silently overwrite prior content")]
    AppendOnFirstChunk,
    #[error("artifact '{0}' stream is closed; no updates allowed after lastChunk")]
    ArtifactStreamClosed(String),
    #[error(
        "artifact '{artifact_id}' chunk out of order: expected chunkIndex {expected}, got {got}"
    )]
    ArtifactChunkOutOfOrder {
        artifact_id: String,
        expected: i64,
        got: i64,
    },
    #[error("artifact '{artifact_id}' stream closed incomplete: {seen} of {total} chunks observed")]
    ArtifactStreamIncomplete {
        artifact_id: String,
        seen: i64,
        total: i64,
    },
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests;
