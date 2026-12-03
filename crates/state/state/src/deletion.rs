//! Bounded, conditional deletion with a durable receiving receipt.

use crate::{StateError, StateKey};

/// An exact live row observed through `StateStore::get_versioned`.
#[derive(Debug, Clone, Copy)]
pub struct ObservedValue<'a> {
    pub key: &'a StateKey,
    pub version: u64,
    /// Raw stored value, before decryption or decoding.
    pub value: &'a str,
}

/// Delete one observed row only while a second observed row is unchanged,
/// atomically creating a permanent receipt at a previously absent key.
#[derive(Debug, Clone, Copy)]
pub struct DeleteWithReceipt<'a> {
    pub target: ObservedValue<'a>,
    pub guard: ObservedValue<'a>,
    /// Optional additional live-row fence, checked in the same atomic commit.
    pub fence: Option<ObservedValue<'a>>,
    pub receipt_key: &'a StateKey,
    pub receipt_value: &'a str,
}

impl DeleteWithReceipt<'_> {
    /// All canonical identities must differ, even when key-kind aliases
    /// render to the same storage identity.
    pub fn validate(&self) -> Result<(), StateError> {
        let target = self.target.key.canonical();
        let guard = self.guard.key.canonical();
        let receipt = self.receipt_key.canonical();
        if target == guard
            || target == receipt
            || guard == receipt
            || self.fence.is_some_and(|fence| {
                let key = fence.key.canonical();
                key == target || key == guard || key == receipt
            })
        {
            return Err(StateError::Backend(
                "guarded deletion requires distinct keys".into(),
            ));
        }
        Ok(())
    }
}
