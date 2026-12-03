//! Reproducible M06 bounded-scan measurement. Build once, then run the binary
//! under the platform time utility so maximum resident memory excludes rustc.

use std::{sync::Arc, time::Duration};

use acteon_state::{
    KeyKind, StateKey, StateStore,
    repair::{RepairQueue, RepairScope},
    scan::{ScanBudget, ScanProgress},
};
use acteon_state_memory::MemoryStateStore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let records = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "1000".into())
        .parse::<usize>()?;
    if ![1_000, 10_000, 100_000].contains(&records) {
        return Err("record count must be 1000, 10000, or 100000".into());
    }
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let seed_started = std::time::Instant::now();
    for index in 0..records {
        store
            .set(
                &StateKey::new("scale", "retained", KeyKind::Chain, format!("c-{index:06}")),
                "retained",
                None,
            )
            .await?;
    }

    let queue = RepairQueue::new("scale")?;
    for index in 0..100 {
        queue
            .enqueue(
                store.as_ref(),
                StateKey::new(
                    "scale",
                    "backlog",
                    KeyKind::Chain,
                    format!("repair-{index:03}"),
                ),
                1,
                i64::try_from(index)?,
            )
            .await?;
    }

    let budget = ScanBudget {
        max_records: 64,
        max_pages: 1,
        page_size: 64,
        max_duration: Duration::from_secs(5),
    };
    let mut progress = ScanProgress::default();
    let scan_started = std::time::Instant::now();
    let mut tick = progress.tick(budget)?;
    while tick
        .next(|after, limit| {
            let store = Arc::clone(&store);
            async move {
                store
                    .scan_keys_by_kind_page_bounded(KeyKind::Chain, after.as_deref(), limit)
                    .await
            }
        })
        .await?
        .is_some()
    {}
    let scan_elapsed = scan_started.elapsed();
    let counts = tick.stats();

    let scope = RepairScope {
        namespace: "scale".into(),
        tenant: "backlog".into(),
    };
    let pending_started = std::time::Instant::now();
    let pending = queue.pending_page(store.as_ref(), &scope, None, 64).await?;
    println!(
        "records={records} fixed_backlog=100 pending_returned={} seed_ms={} sweep_records={} sweep_examined={} sweep_pages={} sweep_backend_requests={} sweep_us={} pending_examined={} pending_backend_requests={} pending_us={}",
        pending.entries.len(),
        seed_started.elapsed().as_millis(),
        counts.records,
        counts.examined,
        counts.pages,
        counts.backend_requests,
        scan_elapsed.as_micros(),
        pending.examined,
        pending.backend_requests,
        pending_started.elapsed().as_micros(),
    );
    Ok(())
}
