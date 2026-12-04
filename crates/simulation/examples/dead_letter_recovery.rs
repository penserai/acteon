//! Simulate durable dead-letter recovery after a lost replay-intent response.
//! Run: cargo run -p acteon-simulation --example dead_letter_recovery
//! This trusted storage simulation never executes a provider. Production callers
//! use the HTTP recovery API, which also enforces current dispatch admission.
use acteon_core::{Action, TenantContext};
use acteon_executor::dlq::recovery::{DeadLetterCommand, DeadLetterStatus};
use acteon_executor::dlq::store::StateDeadLetterSink;
use acteon_executor::{DeadLetterSelection, DeadLetterSink};
use acteon_state_memory::MemoryStateStore;
use acteon_time::SystemClock;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state = Arc::new(MemoryStateStore::new());
    let sink = StateDeadLetterSink::new(state.clone(), Arc::new(SystemClock::default()), None);
    let original = Action::new(
        "example",
        "tenant",
        "email",
        "send",
        serde_json::json!({"message":"retain me"}),
    );
    sink.push(original.clone(), "connection lost".into(), 3)
        .await?;
    let selection = DeadLetterSelection {
        scope: TenantContext::new("example", "tenant"),
        operations: vec![("email".into(), "send".into())],
    };
    let page = sink.page(&selection, None, 10).await?;
    let failure = page.entries.first().ok_or("missing retained failure")?;
    let id = &failure.entry.id;
    let request = DeadLetterCommand::Claim {
        request_id: uuid::Uuid::new_v4().to_string(),
        owner: "operator-one".into(),
        lease_seconds: 60,
    };
    let claimed = sink.transition(&selection, id, &request).await?;
    let DeadLetterStatus::Claimed { claim, .. } = claimed.record.status else {
        return Err("entry was not claimed".into());
    };
    // Reconstruct the sink over the same backend, as after a gateway restart.
    let restarted = StateDeadLetterSink::new(state, Arc::new(SystemClock::default()), None);
    assert!(
        !restarted
            .transition(&selection, id, &request)
            .await?
            .applied
    );
    let intent = DeadLetterCommand::StartReplay {
        claim: claim.clone(),
    };
    assert!(restarted.transition(&selection, id, &intent).await?.applied);
    // Pretend the response was lost: the same transition cannot authorize a resend.
    assert!(!restarted.transition(&selection, id, &intent).await?.applied);
    let unresolved = restarted
        .inspect(&selection, id)
        .await?
        .ok_or("lost original")?;
    assert_eq!(unresolved.entry.action.id, original.id);
    assert_eq!(unresolved.entry.action.payload, original.payload);
    assert_eq!(unresolved.entry.timestamp, failure.entry.timestamp);
    let resolution = DeadLetterCommand::Reconcile {
        expected_claim: claim,
        resolved_by: "operator-two".into(),
        evidence: "Simulation confirms no provider was called".into(),
        discard: true,
    };
    assert!(
        restarted
            .transition(&selection, id, &resolution)
            .await?
            .applied
    );
    assert!(
        !restarted
            .transition(&selection, id, &resolution)
            .await?
            .applied
    );
    let resolved = restarted
        .inspect(&selection, id)
        .await?
        .ok_or("lost receipt")?;
    assert!(resolved.resolved());
    assert_eq!(resolved.entry.action.payload, original.payload);
    println!(
        "Retained {id}: restart, stable claim, single replay intent and explicit reconciliation verified."
    );
    Ok(())
}
