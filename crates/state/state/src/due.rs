//! Shared context validation for bounded timeout and chain-ready index pages.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::StateError;

/// A maintained due-work index. Its rows are discovery hints, not admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DueIndex {
    Timeout,
    ChainReady,
}

impl DueIndex {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Timeout => "timeout_index",
            Self::ChainReady => "chain_ready_index",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Cursor<T> {
    identity: String,
    horizon_ms: i64,
    position: T,
}

pub fn validate_limit(limit: usize) -> Result<(), StateError> {
    if !(1..=1_000).contains(&limit) {
        return Err(StateError::Backend("invalid due-index page limit".into()));
    }
    Ok(())
}

pub fn decode_position<T: DeserializeOwned>(
    after: Option<&str>,
    identity: &str,
    horizon_ms: i64,
) -> Result<Option<T>, StateError> {
    after
        .map(|raw| {
            let cursor: Cursor<T> = serde_json::from_str(raw)
                .map_err(|_| StateError::Backend("invalid due-index cursor".into()))?;
            if cursor.identity != identity || cursor.horizon_ms != horizon_ms {
                return Err(StateError::Backend(
                    "due-index cursor context changed".into(),
                ));
            }
            Ok(cursor.position)
        })
        .transpose()
}

pub fn encode_position<T: Serialize>(
    position: T,
    identity: &str,
    horizon_ms: i64,
) -> Result<String, StateError> {
    serde_json::to_string(&Cursor {
        identity: identity.to_owned(),
        horizon_ms,
        position,
    })
    .map_err(|error| StateError::Serialization(error.to_string()))
}
