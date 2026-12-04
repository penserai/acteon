use acteon_core::{Silence, SilenceMatcher, TimeInterval, silence::MatchOp};
use chrono::{Duration, Utc};

use super::catalog_discovery::assert_hint;
use crate::schedules::ScheduleRecord;
use crate::{StateError, StateStore, schedules};

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    verify(store)
        .await
        .map_err(|error| StateError::Backend(error.to_string()))
}

async fn verify(store: &dyn StateStore) -> Result<(), schedules::ScheduleError> {
    let now = Utc::now();
    let interval = TimeInterval {
        name: "catalog-schedule".into(),
        namespace: "schedule-test".into(),
        tenant: "tenant".into(),
        time_ranges: vec![],
        location: None,
        description: None,
        created_by: "test".into(),
        created_at: now,
        updated_at: now,
    };
    schedules::create(store, &interval).await?;
    assert_hint(
        store,
        &interval.key(),
        &interval.namespace,
        &interval.tenant,
        true,
    )
    .await?;
    assert!(matches!(
        schedules::create(store, &interval).await,
        Err(schedules::ScheduleError::Conflict(_))
    ));
    let observed =
        schedules::load_interval(store, &interval.namespace, &interval.tenant, &interval.name)
            .await?
            .unwrap();
    let mut changed = interval.clone();
    changed.description = Some("updated".into());
    assert!(schedules::replace_observed(store, &observed, &changed).await?);
    assert!(!schedules::delete_observed(store, &observed).await?);
    let observed =
        schedules::load_interval(store, &interval.namespace, &interval.tenant, &interval.name)
            .await?
            .unwrap();
    assert!(schedules::delete_observed(store, &observed).await?);
    assert_hint(
        store,
        &interval.key(),
        &interval.namespace,
        &interval.tenant,
        false,
    )
    .await?;

    let silence = Silence {
        id: "catalog-silence".into(),
        namespace: "schedule-test".into(),
        tenant: "tenant".into(),
        matchers: vec![SilenceMatcher::new("severity", "critical", MatchOp::Equal).unwrap()],
        starts_at: now + Duration::hours(1),
        ends_at: now + Duration::hours(2),
        created_by: "test".into(),
        comment: "future window".into(),
        created_at: now,
        updated_at: now,
    };
    schedules::create(store, &silence).await?;
    assert_hint(
        store,
        &silence.key(),
        &silence.namespace,
        &silence.tenant,
        true,
    )
    .await?;
    let observed = schedules::load_silence(store, &silence.id).await?.unwrap();
    assert!(schedules::expire_silence(store, &observed, now).await?);
    assert!(!schedules::delete_observed(store, &observed).await?);
    let expired = schedules::load_silence(store, &silence.id).await?.unwrap();
    assert_eq!(expired.value().starts_at, silence.starts_at);
    assert_eq!(expired.value().ends_at, now);
    assert_eq!(expired.value().created_at, silence.created_at);
    assert!(!expired.value().is_active_at(now + Duration::hours(1)));
    assert!(schedules::delete_observed(store, &expired).await?);
    assert_hint(
        store,
        &silence.key(),
        &silence.namespace,
        &silence.tenant,
        false,
    )
    .await?;
    Ok(())
}
