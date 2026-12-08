use super::*;
use serde_json::json;

// --- TaskState classification ---

#[test]
fn terminal_states_classified() {
    for s in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Canceled,
        TaskState::Rejected,
    ] {
        assert!(s.is_terminal(), "{s:?} should be terminal");
        assert!(!s.is_in_progress(), "{s:?} should not be in_progress");
        assert!(!s.is_interrupt(), "{s:?} should not be interrupt");
    }
}

#[test]
fn interrupt_states_classified() {
    for s in [TaskState::InputRequired, TaskState::AuthRequired] {
        assert!(s.is_interrupt(), "{s:?} should be interrupt");
        assert!(!s.is_terminal(), "{s:?} should not be terminal");
        assert!(s.is_in_progress(), "{s:?} should be in_progress");
    }
}

#[test]
fn in_progress_states_classified() {
    for s in [TaskState::Submitted, TaskState::Working] {
        assert!(s.is_in_progress());
        assert!(!s.is_terminal());
        assert!(!s.is_interrupt());
    }
}

// --- Transitions ---

#[test]
fn submitted_can_go_to_working() {
    assert!(TaskState::Submitted.can_transition_to(TaskState::Working));
}

#[test]
fn submitted_can_be_rejected_directly() {
    assert!(TaskState::Submitted.can_transition_to(TaskState::Rejected));
}

#[test]
fn submitted_cannot_complete_directly() {
    assert!(!TaskState::Submitted.can_transition_to(TaskState::Completed));
}

#[test]
fn working_can_interrupt() {
    assert!(TaskState::Working.can_transition_to(TaskState::InputRequired));
    assert!(TaskState::Working.can_transition_to(TaskState::AuthRequired));
}

#[test]
fn working_can_complete_fail_cancel() {
    for next in [TaskState::Completed, TaskState::Failed, TaskState::Canceled] {
        assert!(TaskState::Working.can_transition_to(next));
    }
}

#[test]
fn interrupts_resume_to_working() {
    for from in [TaskState::InputRequired, TaskState::AuthRequired] {
        assert!(from.can_transition_to(TaskState::Working));
    }
}

#[test]
fn interrupts_cannot_complete_directly() {
    for from in [TaskState::InputRequired, TaskState::AuthRequired] {
        assert!(!from.can_transition_to(TaskState::Completed));
    }
}

#[test]
fn interrupts_cannot_be_rejected() {
    for from in [TaskState::InputRequired, TaskState::AuthRequired] {
        assert!(!from.can_transition_to(TaskState::Rejected));
    }
}

#[test]
fn terminal_states_have_no_transitions() {
    for from in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Canceled,
        TaskState::Rejected,
    ] {
        for to in [
            TaskState::Submitted,
            TaskState::Working,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Canceled,
            TaskState::InputRequired,
            TaskState::AuthRequired,
            TaskState::Rejected,
        ] {
            assert!(
                !from.can_transition_to(to),
                "{from:?} should be terminal but allowed transition to {to:?}"
            );
        }
    }
}

// --- Part ---

#[test]
fn part_text_validates() {
    Part::text("hello").validate().unwrap();
}

#[test]
fn part_data_validates() {
    Part::data(json!({"k": "v"})).validate().unwrap();
}

#[test]
fn part_url_validates() {
    Part::url("https://example.com/doc.pdf").validate().unwrap();
}

#[test]
fn part_rejects_empty() {
    let p = Part::default();
    assert_eq!(p.validate(), Err(TaskValidationError::EmptyPart));
}

#[test]
fn part_rejects_ambiguous() {
    let mut p = Part::text("hello");
    p.url = Some("https://example.com".into());
    assert_eq!(p.validate(), Err(TaskValidationError::AmbiguousPart));
}

#[test]
fn part_text_capped() {
    let mut p = Part::text("x");
    p.text = Some("x".repeat(MAX_PART_TEXT_BYTES + 1));
    assert_eq!(p.validate(), Err(TaskValidationError::PartTextTooLong));
}

#[test]
fn part_raw_capped() {
    let mut p = Part::raw_base64("Zg==");
    p.raw = Some("x".repeat(MAX_PART_RAW_BYTES + 1));
    assert_eq!(p.validate(), Err(TaskValidationError::PartRawTooLong));
}

// --- Adversarial Phase 5: exact-boundary part bloat ---

/// A part holding *exactly* `MAX_PART_TEXT_BYTES` bytes must be
/// accepted. The cap is strictly-greater-than, not
/// greater-than-or-equal — make sure that contract is honoured at
/// the off-by-one boundary.
#[test]
fn part_text_exactly_at_cap_accepted() {
    let mut p = Part::text("x");
    p.text = Some("x".repeat(MAX_PART_TEXT_BYTES));
    assert!(
        p.validate().is_ok(),
        "{MAX_PART_TEXT_BYTES}-byte text must be accepted"
    );
}

/// One byte over the cap must be rejected. Pairs with the
/// at-cap test above to pin the boundary precisely.
#[test]
fn part_text_one_byte_over_cap_rejected() {
    let mut p = Part::text("x");
    p.text = Some("x".repeat(MAX_PART_TEXT_BYTES + 1));
    assert_eq!(p.validate(), Err(TaskValidationError::PartTextTooLong));
}

/// Same boundary check for the raw-base64 path.
#[test]
fn part_raw_exactly_at_cap_accepted() {
    let mut p = Part::raw_base64("Zg==");
    p.raw = Some("x".repeat(MAX_PART_RAW_BYTES));
    assert!(p.validate().is_ok());
}

/// And for the data (JSON) path — the cap is measured against the
/// serialized JSON, so a string of length `cap - 2` exactly hits
/// the limit (quotes contribute 2 bytes).
#[test]
fn part_data_exactly_at_cap_accepted() {
    let payload = "x".repeat(MAX_PART_DATA_BYTES - 2);
    let p = Part::data(serde_json::Value::String(payload));
    assert!(p.validate().is_ok());
}

#[test]
fn part_data_one_byte_over_cap_rejected() {
    // String length `cap - 1` serializes to `cap + 1` bytes
    // (two quotes), past the cap.
    let payload = "x".repeat(MAX_PART_DATA_BYTES - 1);
    let p = Part::data(serde_json::Value::String(payload));
    assert_eq!(p.validate(), Err(TaskValidationError::PartDataTooLong));
}

// --- Message ---

#[test]
fn message_text_validates() {
    Message::text("msg-1", Role::User, "hi").validate().unwrap();
}

#[test]
fn message_rejects_empty_parts() {
    let mut m = Message::text("msg-1", Role::User, "hi");
    m.parts.clear();
    assert_eq!(m.validate(), Err(TaskValidationError::MessageHasNoParts));
}

#[test]
fn message_rejects_too_many_parts() {
    let mut m = Message::text("msg-1", Role::User, "hi");
    for _ in 0..MAX_PARTS_PER_CONTAINER {
        m.parts.push(Part::text("p"));
    }
    assert_eq!(m.validate(), Err(TaskValidationError::TooManyParts));
}

#[test]
fn message_validates_reference_task_ids() {
    let mut m = Message::text("msg-1", Role::User, "hi");
    m.reference_task_ids = vec!["task-1".into(), "bad/id".into()];
    assert!(matches!(
        m.validate(),
        Err(TaskValidationError::InvalidIdChar {
            field: "referenceTaskIds",
            ..
        })
    ));
}

#[test]
fn message_caps_reference_task_ids() {
    let mut m = Message::text("msg-1", Role::User, "hi");
    m.reference_task_ids = (0..=MAX_REFERENCE_TASK_IDS)
        .map(|i| format!("task-{i}"))
        .collect();
    assert_eq!(
        m.validate(),
        Err(TaskValidationError::TooManyReferenceTaskIds)
    );
}

// --- Artifact ---

#[test]
fn artifact_validates() {
    Artifact::new("art-1", vec![Part::text("done")])
        .validate()
        .unwrap();
}

#[test]
fn artifact_rejects_empty_parts() {
    let a = Artifact::new("art-1", vec![]);
    assert_eq!(a.validate(), Err(TaskValidationError::ArtifactHasNoParts));
}

// --- Task transitions ---

fn sample_task() -> Task {
    Task::new("task-1", "agents", "demo")
}

#[test]
fn task_starts_in_submitted() {
    let t = sample_task();
    assert_eq!(t.status.state, TaskState::Submitted);
    t.validate().unwrap();
}

#[test]
fn task_legal_happy_path() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::Completed, None).unwrap();
    assert_eq!(t.status.state, TaskState::Completed);
    assert!(t.status.state.is_terminal());
}

#[test]
fn task_interrupt_then_resume() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::InputRequired, None).unwrap();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::Completed, None).unwrap();
}

#[test]
fn task_rejects_illegal_transition() {
    let mut t = sample_task();
    let err = t.transition_to(TaskState::Completed, None).unwrap_err();
    assert!(matches!(
        err,
        TaskValidationError::IllegalTransition {
            from: TaskState::Submitted,
            to: TaskState::Completed,
        }
    ));
}

#[test]
fn task_cannot_resurrect_after_terminal() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::Completed, None).unwrap();
    assert!(t.transition_to(TaskState::Working, None).is_err());
}

#[test]
fn task_status_message_validated_on_transition() {
    let mut t = sample_task();
    let mut bad = Message::text("msg-1", Role::Agent, "x");
    bad.parts.clear();
    let err = t.transition_to(TaskState::Working, Some(bad)).unwrap_err();
    assert_eq!(err, TaskValidationError::MessageHasNoParts);
    // State must not have changed.
    assert_eq!(t.status.state, TaskState::Submitted);
}

#[test]
fn task_append_history_caps() {
    let mut t = sample_task();
    // Fill to the cap.
    for i in 0..MAX_HISTORY_LEN {
        t.append_history(Message::text(format!("m-{i}"), Role::User, "x"))
            .unwrap();
    }
    // One more should fail.
    let err = t
        .append_history(Message::text("overflow", Role::User, "x"))
        .unwrap_err();
    assert_eq!(err, TaskValidationError::HistoryFull);
}

#[test]
fn task_upsert_artifact_replaces_when_not_appending() {
    let mut t = sample_task();
    t.upsert_artifact(Artifact::new("art-1", vec![Part::text("first")]), false)
        .unwrap();
    t.upsert_artifact(Artifact::new("art-1", vec![Part::text("second")]), false)
        .unwrap();
    assert_eq!(t.artifacts.len(), 1);
    assert_eq!(t.artifacts[0].parts[0].text.as_deref(), Some("second"));
}

#[test]
fn task_upsert_artifact_appends() {
    let mut t = sample_task();
    t.upsert_artifact(Artifact::new("art-1", vec![Part::text("a")]), false)
        .unwrap();
    t.upsert_artifact(Artifact::new("art-1", vec![Part::text("b")]), true)
        .unwrap();
    assert_eq!(t.artifacts.len(), 1);
    assert_eq!(t.artifacts[0].parts.len(), 2);
}

#[test]
fn task_upsert_artifact_caps_count() {
    let mut t = sample_task();
    for i in 0..MAX_ARTIFACTS_LEN {
        t.upsert_artifact(
            Artifact::new(format!("art-{i}"), vec![Part::text("x")]),
            false,
        )
        .unwrap();
    }
    let err = t
        .upsert_artifact(Artifact::new("overflow", vec![Part::text("x")]), false)
        .unwrap_err();
    assert_eq!(err, TaskValidationError::TooManyArtifacts);
}

#[test]
fn task_validate_rejects_bad_namespace() {
    let mut t = sample_task();
    t.namespace = "bad/ns".into();
    assert!(matches!(
        t.validate(),
        Err(TaskValidationError::InvalidFragmentChar {
            field: "namespace",
            ..
        })
    ));
}

// --- Wire format ---

#[test]
fn task_serializes_camel_case() {
    let mut t = sample_task();
    t.context_id = Some("ctx-1".into());
    let v = serde_json::to_value(&t).unwrap();
    // Top-level Acteon and A2A fields are camelCase.
    assert!(v.get("contextId").is_some(), "contextId missing: {v}");
    assert!(v.get("createdAt").is_some(), "createdAt missing: {v}");
    assert!(v.get("updatedAt").is_some(), "updatedAt missing: {v}");
    // status nested object is also camelCase.
    let status = v.get("status").unwrap();
    assert!(status.get("state").is_some());
    assert!(status.get("timestamp").is_some());
}

#[test]
fn message_serializes_camel_case() {
    let mut m = Message::text("msg-1", Role::Agent, "hi");
    m.context_id = Some("ctx".into());
    m.task_id = Some("task".into());
    m.reference_task_ids = vec!["t-1".into()];
    let v = serde_json::to_value(&m).unwrap();
    assert!(v.get("messageId").is_some());
    assert!(v.get("contextId").is_some());
    assert!(v.get("taskId").is_some());
    assert!(v.get("referenceTaskIds").is_some());
}

#[test]
fn role_serializes_snake_case() {
    assert_eq!(serde_json::to_value(Role::User).unwrap(), json!("user"));
    assert_eq!(serde_json::to_value(Role::Agent).unwrap(), json!("agent"));
}

#[test]
fn task_state_serializes_snake_case() {
    assert_eq!(
        serde_json::to_value(TaskState::InputRequired).unwrap(),
        json!("input_required"),
    );
    assert_eq!(
        serde_json::to_value(TaskState::AuthRequired).unwrap(),
        json!("auth_required"),
    );
}

#[test]
fn task_roundtrip_serde() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.append_history(Message::text("msg-1", Role::User, "hi"))
        .unwrap();
    t.upsert_artifact(
        Artifact::new("art-1", vec![Part::data(json!({"k": 1}))]),
        false,
    )
    .unwrap();
    let j = serde_json::to_string(&t).unwrap();
    let back: Task = serde_json::from_str(&j).unwrap();
    assert_eq!(back.id, t.id);
    assert_eq!(back.status.state, TaskState::Working);
    assert_eq!(back.history.len(), 1);
    assert_eq!(back.artifacts.len(), 1);
}

// --- Hardening: staleness / TTL ---

#[test]
fn fresh_task_not_stale() {
    let t = sample_task();
    assert!(!t.is_stale());
}

#[test]
fn stale_when_no_progress_past_ttl() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    let future = Utc::now() + chrono::Duration::milliseconds(t.working_ttl_ms + 1);
    assert!(t.is_stale_at(future));
}

#[test]
fn terminal_task_never_stale() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::Completed, None).unwrap();
    // Even far in the future, a completed task is not "stale" —
    // staleness is a zombie indicator, not an "old" indicator.
    let far_future = Utc::now() + chrono::Duration::days(365);
    assert!(!t.is_stale_at(far_future));
}

#[test]
fn record_progress_resets_staleness() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    // Manually wind back last_progress_at to simulate an old task.
    t.last_progress_at = Some(Utc::now() - chrono::Duration::milliseconds(t.working_ttl_ms + 5));
    assert!(t.is_stale());
    t.record_progress();
    assert!(!t.is_stale());
}

#[test]
fn artifact_upsert_bumps_last_progress() {
    let mut t = sample_task();
    let before = t.last_progress_at.unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    t.upsert_artifact(Artifact::new("art-1", vec![Part::text("x")]), false)
        .unwrap();
    assert!(t.last_progress_at.unwrap() > before);
}

#[test]
fn validate_rejects_zero_ttl() {
    let mut t = sample_task();
    t.working_ttl_ms = 0;
    assert!(matches!(
        t.validate(),
        Err(TaskValidationError::WorkingTtlNonPositive(0))
    ));
}

#[test]
fn validate_rejects_ttl_above_cap() {
    let mut t = sample_task();
    t.working_ttl_ms = MAX_WORKING_TTL_MS + 1;
    assert!(matches!(
        t.validate(),
        Err(TaskValidationError::WorkingTtlTooLong(_))
    ));
}

#[test]
fn with_working_ttl_validates() {
    let t = Task::new("t", "ns", "tn").with_working_ttl(60_000).unwrap();
    assert_eq!(t.working_ttl_ms, 60_000);
    assert!(Task::new("t", "ns", "tn").with_working_ttl(-1).is_err());
}

// --- Hardening: pending approval link ---

#[test]
fn set_pending_approval_records_id() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::InputRequired, None).unwrap();
    t.set_pending_approval("appr-7");
    assert_eq!(t.pending_approval_id.as_deref(), Some("appr-7"));
}

#[test]
fn resuming_to_working_clears_pending_approval() {
    let mut t = sample_task();
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::AuthRequired, None).unwrap();
    t.set_pending_approval("appr-1");
    t.transition_to(TaskState::Working, None).unwrap();
    assert!(t.pending_approval_id.is_none());
}

#[test]
fn canceling_an_interrupt_clears_pending_approval() {
    let mut t = Task::new("task-1", "agents", "demo");
    t.transition_to(TaskState::Working, None).unwrap();
    t.transition_to(TaskState::InputRequired, None).unwrap();
    t.set_pending_approval("appr-1");
    t.transition_to(TaskState::Canceled, None).unwrap();
    assert!(t.pending_approval_id.is_none());
}

#[test]
fn validate_rejects_bad_approval_id() {
    let mut t = sample_task();
    t.pending_approval_id = Some("bad/id".into());
    assert!(matches!(
        t.validate(),
        Err(TaskValidationError::InvalidIdChar {
            field: "pendingApprovalId",
            ..
        })
    ));
}

// (chunk sequencing tests live in `bus_stream::tests` since
// `chunkIndex` / `totalChunks` are properties of the
// `TaskArtifactUpdateEvent` envelope, not the Artifact itself.)

// --- Hardening: message self-reference ---

#[test]
fn message_self_reference_via_own_task_id_rejected() {
    let mut m = Message::text("msg-1", Role::User, "hi");
    m.task_id = Some("task-1".into());
    m.reference_task_ids = vec!["task-1".into()];
    assert!(matches!(
        m.validate(),
        Err(TaskValidationError::SelfReferenceTaskId(_))
    ));
}

#[test]
fn task_validate_rejects_history_message_referencing_parent() {
    let mut t = sample_task();
    let mut m = Message::text("msg-1", Role::Agent, "x");
    // The message doesn't carry its own task_id but lives inside
    // a Task whose `id` it cites — the trivial 1-hop cycle.
    m.reference_task_ids = vec!["task-1".into()];
    // Bypass the public append_history validation (which uses
    // Message::validate without a parent) and shove it directly.
    t.history.push(m);
    assert!(matches!(
        t.validate(),
        Err(TaskValidationError::SelfReferenceTaskId(_))
    ));
}

#[test]
fn message_validate_in_task_uses_supplied_parent() {
    let mut m = Message::text("msg-1", Role::User, "hi");
    m.reference_task_ids = vec!["task-99".into()];
    m.validate_in_task("task-99").unwrap_err();
    m.validate_in_task("task-other").unwrap();
}

// --- Artifact-stream gatekeeper (apply_artifact_event) ---

fn artifact_chunk(
    artifact_id: &str,
    index: i64,
    last: bool,
) -> crate::bus_stream::TaskArtifactUpdateEvent {
    crate::bus_stream::TaskArtifactUpdateEvent::chunk(
        "task-1",
        Artifact::new(artifact_id, vec![Part::text("x")]),
        index,
        last,
    )
}

#[test]
fn artifact_event_clean_chunk_sequence() {
    let mut t = Task::new("task-1", "agents", "demo");
    t.apply_artifact_event(&artifact_chunk("art", 0, false))
        .unwrap();
    t.apply_artifact_event(&artifact_chunk("art", 1, false))
        .unwrap();
    t.apply_artifact_event(&artifact_chunk("art", 2, true))
        .unwrap();
    assert!(t.artifact_streams["art"].closed);
    assert_eq!(t.artifacts.len(), 1);
    assert_eq!(t.artifacts[0].parts.len(), 3);
}

#[test]
fn artifact_event_rejects_update_after_close() {
    let mut t = Task::new("task-1", "agents", "demo");
    let shot = || {
        crate::bus_stream::TaskArtifactUpdateEvent::single_shot(
            "task-1",
            Artifact::new("art", vec![Part::text("x")]),
        )
    };
    t.apply_artifact_event(&shot()).unwrap();
    // single_shot carries last_chunk = true, so the stream is closed.
    let err = t.apply_artifact_event(&shot()).unwrap_err();
    assert!(matches!(err, TaskValidationError::ArtifactStreamClosed(_)));
}

#[test]
fn artifact_event_rejects_out_of_order_chunk() {
    let mut t = Task::new("task-1", "agents", "demo");
    t.apply_artifact_event(&artifact_chunk("art", 0, false))
        .unwrap();
    // Skipping index 1 is a gap — rejected, not silently applied.
    let err = t
        .apply_artifact_event(&artifact_chunk("art", 2, false))
        .unwrap_err();
    assert!(matches!(
        err,
        TaskValidationError::ArtifactChunkOutOfOrder {
            expected: 1,
            got: 2,
            ..
        }
    ));
}

#[test]
fn artifact_event_rejects_incomplete_on_close() {
    // A closing chunk that asserts more totalChunks than its own
    // index implies missing chunks.
    let mut t = Task::new("task-1", "agents", "demo");
    t.apply_artifact_event(&artifact_chunk("art", 0, false))
        .unwrap();
    let mut closing = artifact_chunk("art", 1, true);
    closing.total_chunks = Some(5);
    let err = t.apply_artifact_event(&closing).unwrap_err();
    assert!(matches!(
        err,
        TaskValidationError::ArtifactStreamIncomplete {
            seen: 2,
            total: 5,
            ..
        }
    ));
}

#[test]
fn artifact_event_complete_close_with_total_ok() {
    // The closing chunk's index is totalChunks - 1 — complete.
    let mut t = Task::new("task-1", "agents", "demo");
    t.apply_artifact_event(&artifact_chunk("art", 0, false))
        .unwrap();
    let mut closing = artifact_chunk("art", 1, true);
    closing.total_chunks = Some(2);
    t.apply_artifact_event(&closing).unwrap();
    assert!(t.artifact_streams["art"].closed);
}
