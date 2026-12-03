//! Persistent history identity. Event retention must never recycle a sequence
//! while a delayed append, receipt, or cleanup request can still address it.

use acteon_state::{CasResult, KeyKind, StateError, StateKey, StateStore};

const ATTEMPTS: usize = 5;

pub(super) async fn initialize(state: &dyn StateStore, key: &StateKey) -> Result<(), StateError> {
    state.check_and_set(key, "0", None).await.map(|_| ())
}

pub(super) async fn allocate(state: &dyn StateStore, key: &StateKey) -> Result<u64, StateError> {
    update(state, key, 0, true).await
}

pub(super) async fn retain(
    state: &dyn StateStore,
    key: &StateKey,
    minimum: u64,
) -> Result<u64, StateError> {
    update(state, key, minimum, false).await
}

async fn update(
    state: &dyn StateStore,
    key: &StateKey,
    minimum: u64,
    allocate: bool,
) -> Result<u64, StateError> {
    let mut observed =
        i64::try_from(minimum).map_err(|error| StateError::Serialization(error.to_string()))?;
    for _ in 0..ATTEMPTS {
        let snapshot = state.get_versioned(key).await?;
        if let Some((raw, _)) = &snapshot {
            observed = observed.max(parse(raw)?);
        }
        if snapshot.is_none() && legacy_history_exists(state, key).await? {
            let floor = i64::MAX;
            if state.check_and_set(key, &floor.to_string(), None).await? {
                if allocate {
                    return Err(StateError::Backend(
                        "legacy history sequence quarantined to prevent ID reuse".into(),
                    ));
                }
                return u64::try_from(floor)
                    .map_err(|error| StateError::Serialization(error.to_string()));
            }
            continue;
        }
        let next = observed
            .checked_add(i64::from(allocate))
            .ok_or_else(|| StateError::Backend("history sequence exhausted".into()))?;
        let saved = if let Some((_, version)) = snapshot {
            state
                .compare_and_swap(key, version, &next.to_string(), None)
                .await?
                == CasResult::Ok
        } else {
            // Preserve an observed floor if a legacy TTL expired during CAS.
            state.check_and_set(key, &next.to_string(), None).await?
        };
        if saved {
            return u64::try_from(next)
                .map_err(|error| StateError::Serialization(error.to_string()));
        }
    }
    Err(StateError::Backend(
        "history counter contention exhausted".into(),
    ))
}

async fn legacy_history_exists(
    state: &dyn StateStore,
    counter: &StateKey,
) -> Result<bool, StateError> {
    let page = state
        .scan_keys_page_bounded(
            counter.namespace.as_str(),
            counter.tenant.as_str(),
            KeyKind::Custom("exec_history".into()),
            Some(&format!("{}:", counter.id)),
            None,
            1,
        )
        .await?;
    if page.entries.is_empty() && page.next_cursor.is_some() {
        return Err(StateError::Backend(
            "legacy history sequence probe requires another bounded page".into(),
        ));
    }
    Ok(!page.entries.is_empty())
}

fn parse(raw: &str) -> Result<i64, StateError> {
    raw.parse::<i64>()
        .map_err(|error| StateError::Serialization(format!("invalid history counter: {error}")))
}
