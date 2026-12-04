use acteon_core::{Silence, SilenceMatcher, TimeInterval, silence::MatchOp};
use acteon_state::{
    KeyKind, StateStore, read_sync_version,
    schedules::{self, ScheduleRecord},
    testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;
use chrono::{Duration, Utc};
use std::sync::Arc;

fn interval() -> TimeInterval {
    TimeInterval {
        name: "window".into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        time_ranges: vec![],
        location: None,
        description: None,
        created_by: "operator".into(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

fn silence() -> Silence {
    let now = Utc::now();
    Silence {
        id: "silence".into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        matchers: vec![SilenceMatcher::new("severity", "critical", MatchOp::Equal).unwrap()],
        starts_at: now + Duration::hours(1),
        ends_at: now + Duration::hours(2),
        created_by: "operator".into(),
        comment: "future maintenance".into(),
        created_at: now,
        updated_at: now,
    }
}

async fn interrupted_creation<T: ScheduleRecord>(record: &T) {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
        store
            .fail_next(
                record.key().kind.clone(),
                WriteOperation::ConditionalBatch,
                timing,
            )
            .unwrap();
        assert!(schedules::create(&store, record).await.is_err());
        let present = store.get(&record.key()).await.unwrap().is_some();
        assert_eq!(present, timing == FaultTiming::After);
        assert_eq!(
            read_sync_version(&store, T::DOMAIN).await.unwrap(),
            i64::from(present)
        );
    }
}

#[tokio::test]
async fn record_and_publication_commit_together_on_interruption() {
    interrupted_creation(&silence()).await;
    interrupted_creation(&interval()).await;
}

#[tokio::test]
async fn competing_interval_creators_cannot_replace_the_winner() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::TimeInterval,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        async move { schedules::create(store.as_ref(), &interval()).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), reached)
        .await
        .unwrap()
        .unwrap();
    let mut winner = interval();
    winner.description = Some("winner".into());
    schedules::create(inner.as_ref(), &winner).await.unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        pending.await.unwrap(),
        Err(schedules::ScheduleError::Conflict(_))
    ));
    assert_eq!(
        schedules::load_interval(inner.as_ref(), "ns", "tenant", "window")
            .await
            .unwrap()
            .unwrap()
            .value()
            .description
            .as_deref(),
        Some("winner")
    );
}

#[tokio::test]
async fn stale_updates_and_deletes_cannot_erase_concurrent_changes() {
    let store = MemoryStateStore::new();
    let original = interval();
    schedules::create(&store, &original).await.unwrap();
    let observed = schedules::load_interval(&store, "ns", "tenant", "window")
        .await
        .unwrap()
        .unwrap();
    let mut winner = original.clone();
    winner.description = Some("winner".into());
    assert!(
        schedules::replace_observed(&store, &observed, &winner)
            .await
            .unwrap()
    );
    let mut stale = original;
    stale.location = Some("UTC".into());
    assert!(
        !schedules::replace_observed(&store, &observed, &stale)
            .await
            .unwrap()
    );
    assert!(!schedules::delete_observed(&store, &observed).await.unwrap());

    let original = silence();
    schedules::create(&store, &original).await.unwrap();
    let observed = schedules::load_silence(&store, &original.id)
        .await
        .unwrap()
        .unwrap();
    assert!(schedules::delete_observed(&store, &observed).await.unwrap());
    let mut replacement = original.clone();
    replacement.tenant = "other".into();
    schedules::create(&store, &replacement).await.unwrap();
    assert!(
        !schedules::expire_silence(&store, &observed, Utc::now())
            .await
            .unwrap()
    );
    assert!(
        !schedules::replace_observed(&store, &observed, &original)
            .await
            .unwrap()
    );
    assert!(!schedules::delete_observed(&store, &observed).await.unwrap());
    assert_eq!(
        schedules::load_silence(&store, "silence")
            .await
            .unwrap()
            .unwrap()
            .value()
            .tenant,
        "other"
    );
}

#[tokio::test]
async fn future_silence_expiration_preserves_identity_and_commits_with_its_revision() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
        let original = silence();
        schedules::create(&store, &original).await.unwrap();
        let observed = schedules::load_silence(&store, &original.id)
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now();
        store
            .fail_next(KeyKind::Silence, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            schedules::expire_silence(&store, &observed, now)
                .await
                .is_err()
        );
        let current = schedules::load_silence(&store, &original.id)
            .await
            .unwrap()
            .unwrap();
        let applied = timing == FaultTiming::After;
        assert_eq!(
            current.value().ends_at,
            if applied { now } else { original.ends_at }
        );
        assert_eq!(current.value().starts_at, original.starts_at);
        assert_eq!(current.value().created_at, original.created_at);
        assert_eq!(current.value().created_by, original.created_by);
        assert_eq!(
            read_sync_version(&store, Silence::DOMAIN).await.unwrap(),
            1 + i64::from(applied)
        );
        assert_eq!(current.value().is_active_at(original.starts_at), !applied);
    }
}

#[tokio::test]
async fn legacy_interval_aliases_cannot_be_read_or_replaced_through_a_different_scope() {
    let store = MemoryStateStore::new();
    let mut legacy = interval();
    legacy.namespace = "ns:part".into();
    assert!(schedules::create(&store, &legacy).await.is_err());
    store
        .set(
            &legacy.key(),
            &serde_json::to_string(&legacy).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(
        schedules::load_interval(&store, "ns", "part:tenant", "window")
            .await
            .is_err()
    );
    let mut alias = legacy.clone();
    alias.namespace = "ns".into();
    alias.tenant = "part:tenant".into();
    assert!(schedules::upsert(&store, &alias).await.is_err());
    let observed = schedules::load_interval(&store, "ns:part", "tenant", "window")
        .await
        .unwrap()
        .unwrap();
    legacy.description = Some("legacy exact-scope update".into());
    assert!(
        schedules::replace_observed(&store, &observed, &legacy)
            .await
            .unwrap()
    );
    let observed = schedules::load_interval(&store, "ns:part", "tenant", "window")
        .await
        .unwrap()
        .unwrap();
    assert!(schedules::delete_observed(&store, &observed).await.unwrap());
}

#[tokio::test]
async fn invalid_replacement_preserves_the_record_and_publication_revision() {
    let store = MemoryStateStore::new();
    let mut original = interval();
    schedules::create(&store, &original).await.unwrap();
    let observed = schedules::load_interval(&store, "ns", "tenant", "window")
        .await
        .unwrap()
        .unwrap();
    let before = store.get_versioned(&original.key()).await.unwrap();
    original.location = Some("not a timezone".into());
    assert!(matches!(
        schedules::replace_observed(&store, &observed, &original).await,
        Err(schedules::ScheduleError::Invalid(_))
    ));
    assert_eq!(store.get_versioned(&original.key()).await.unwrap(), before);
    assert_eq!(
        read_sync_version(&store, TimeInterval::DOMAIN)
            .await
            .unwrap(),
        1
    );
}
