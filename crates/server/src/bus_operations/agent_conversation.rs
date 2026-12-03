use acteon_core::Conversation;
use acteon_state::{KeyKind, StateKey, StateStore};

const MAX_CAS_RETRY_ATTEMPTS: u32 = 8;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CasUpdateError<E> {
    #[error(transparent)]
    State(#[from] acteon_state::StateError),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
    #[error("state record is missing")]
    Missing,
    #[error("transition rejected")]
    Rejected(E),
    #[error("state changed throughout the bounded retry window")]
    Contention,
}

/// Atomically apply a domain transition to a JSON-backed state row.
///
/// The transition is re-evaluated against the latest value after a CAS
/// conflict, so callers cannot accidentally reintroduce a load-then-set race.
pub(crate) async fn cas_update<T, F, E>(
    store: &dyn StateStore,
    key: &StateKey,
    mut transition: F,
) -> Result<T, CasUpdateError<E>>
where
    T: serde::Serialize + serde::de::DeserializeOwned,
    F: FnMut(&mut T) -> Result<(), E>,
{
    for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
        let Some((raw, version)) = store.get_versioned(key).await? else {
            return Err(CasUpdateError::Missing);
        };
        let mut current: T = serde_json::from_str(&raw)?;
        transition(&mut current).map_err(CasUpdateError::Rejected)?;
        let payload = serde_json::to_string(&current)?;
        match store.compare_and_swap(key, version, &payload, None).await? {
            acteon_state::CasResult::Ok => return Ok(current),
            acteon_state::CasResult::Conflict { .. } => {}
        }
    }
    Err(CasUpdateError::Contention)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ConversationLoadError {
    #[error(transparent)]
    State(#[from] acteon_state::StateError),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
    #[error("conversation is missing")]
    Missing,
    #[error("conversation identity does not match its storage key")]
    InvalidIdentity,
}

/// Load a conversation through its canonical tenant-scoped identity.
pub(crate) async fn load(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    conversation_id: &str,
) -> Result<Conversation, ConversationLoadError> {
    let key = StateKey::new(namespace, tenant, KeyKind::BusConversation, conversation_id);
    let raw = store
        .get(&key)
        .await?
        .ok_or(ConversationLoadError::Missing)?;
    let conversation: Conversation = serde_json::from_str(&raw)?;
    if conversation.namespace != namespace
        || conversation.tenant != tenant
        || conversation.conversation_id != conversation_id
    {
        return Err(ConversationLoadError::InvalidIdentity);
    }
    Ok(conversation)
}
