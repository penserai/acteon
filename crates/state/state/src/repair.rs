//! Durable discovery tickets. Tickets never grant execution authority; workers
//! reload canonical state and use their existing transition/effect protocols.
//!
//! Producers write canonical state first, then enqueue. A slower canonical sweep
//! must repair the intervening crash gap. Each enqueue has an immutable unique
//! identity, so acknowledging old work cannot delete a newer mutation's ticket,
//! even if storage revisions restart at one after deletion/recreation.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{BoundedStateScanPage, CasResult, KeyKind, StateError, StateKey, StateStore};

const CATALOG_NAMESPACE: &str = "_acteon";
const CATALOG_TENANT: &str = "recovery";

/// A catalog entry supports scoped native queries and tenant rotation without
/// scanning all canonical history. Entries are retained until explicit cleanup;
/// empty scopes can be retired without losing concurrent enqueue discovery.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairScope {
    pub namespace: String,
    pub tenant: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairTicket {
    generation: Uuid,
    pub record: StateKey,
    /// Canonical revision that prompted this hint. It is diagnostic/discovery
    /// metadata, never a substitute for reloading the current canonical record.
    pub record_version: u64,
    pub created_at_ms: i64,
}

/// A versioned read of an immutable ticket. Only this exact ticket can be acknowledged.
#[derive(Debug)]
pub struct PendingRepair {
    pub ticket: RepairTicket,
    key: StateKey,
    version: u64,
}

#[derive(Debug, Clone)]
pub struct RepairQueue {
    kind: KeyKind,
    catalog_kind: KeyKind,
}

impl RepairQueue {
    pub fn new(domain: &str) -> Result<Self, StateError> {
        if domain.is_empty()
            || domain.len() > 64
            || !domain
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        {
            return Err(StateError::Backend("invalid repair domain".into()));
        }
        Ok(Self {
            kind: KeyKind::Custom(format!("repair_{domain}")),
            catalog_kind: KeyKind::Custom(format!("repair_scopes_{domain}")),
        })
    }

    fn scope_key(&self, scope: &RepairScope) -> Result<StateKey, StateError> {
        validate_scope(scope)?;
        Ok(StateKey::new(
            CATALOG_NAMESPACE,
            CATALOG_TENANT,
            self.catalog_kind.clone(),
            encode(scope)?,
        ))
    }

    fn ticket_key(&self, ticket: &RepairTicket) -> StateKey {
        StateKey::new(
            ticket.record.namespace.clone(),
            ticket.record.tenant.clone(),
            self.kind.clone(),
            ticket.generation.to_string(),
        )
    }

    /// Register a scope after writing a ticket. A bounded canonical/ticket audit
    /// also recovers a crash between those writes or a lost catalog record.
    pub async fn register_scope(
        &self,
        store: &dyn StateStore,
        scope: &RepairScope,
    ) -> Result<(), StateError> {
        // Deterministic overwrite also repairs a corrupt catalog value; an
        // existing-but-unreadable entry must not permanently hide this scope.
        store
            .set(&self.scope_key(scope)?, &encode(scope)?, None)
            .await?;
        Ok(())
    }

    pub async fn enqueue(
        &self,
        store: &dyn StateStore,
        record: StateKey,
        record_version: u64,
        created_at_ms: i64,
    ) -> Result<RepairTicket, StateError> {
        let scope = RepairScope {
            namespace: record.namespace.to_string(),
            tenant: record.tenant.to_string(),
        };
        validate_scope(&scope)?;
        let ticket = RepairTicket {
            generation: Uuid::now_v7(),
            record,
            record_version,
            created_at_ms,
        };
        if !store
            .check_and_set(&self.ticket_key(&ticket), &encode(&ticket)?, None)
            .await?
        {
            return Err(StateError::Backend(
                "repair ticket identity collision".into(),
            ));
        }
        self.register_scope(store, &scope).await?;
        Ok(ticket)
    }

    /// Query maintained scope hints. Missing indexes can omit scopes; drive
    /// [`Self::audit_page`] separately to restore discovery from durable tickets.
    pub async fn scopes_page(
        &self,
        store: &dyn StateStore,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        store
            .scan_hint_keys_page(
                CATALOG_NAMESPACE,
                CATALOG_TENANT,
                self.catalog_kind.clone(),
                after,
                limit,
            )
            .await
    }

    pub fn decode_scope(&self, key: &str, raw: &str) -> Result<RepairScope, StateError> {
        let scope: RepairScope = serde_json::from_str(raw)
            .map_err(|error| StateError::Serialization(error.to_string()))?;
        if self.scope_key(&scope)?.canonical() != key {
            return Err(StateError::Backend("repair scope identity mismatch".into()));
        }
        Ok(scope)
    }

    /// Query maintained ticket hints for one scope. This is not an authoritative
    /// absence check: the independent ticket audit repairs missing index entries.
    pub async fn pending_page(
        &self,
        store: &dyn StateStore,
        scope: &RepairScope,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        validate_scope(scope)?;
        store
            .scan_hint_keys_page(
                &scope.namespace,
                &scope.tenant,
                self.kind.clone(),
                after,
                limit,
            )
            .await
    }

    /// Slower audit of persisted tickets, including rows omitted by a lost hint
    /// index. It is deliberately separate from the normal scoped hint queries.
    pub async fn audit_page(
        &self,
        store: &dyn StateStore,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        store
            .scan_keys_by_kind_page_bounded(self.kind.clone(), after, limit)
            .await
    }

    /// Revalidate a persisted ticket and restore its scope discovery. A same-value
    /// CAS refreshes indexes through the normal mutation path. It changes the
    /// storage revision, so a concurrent stale acknowledgement safely retries.
    pub async fn restore_ticket_scope(
        &self,
        store: &dyn StateStore,
        key: &str,
        raw: &str,
    ) -> Result<bool, StateError> {
        let ticket: RepairTicket = serde_json::from_str(raw)
            .map_err(|error| StateError::Serialization(error.to_string()))?;
        if self.ticket_key(&ticket).canonical() != key {
            return Err(StateError::Backend("repair audit identity mismatch".into()));
        }
        let scope = RepairScope {
            namespace: ticket.record.namespace.to_string(),
            tenant: ticket.record.tenant.to_string(),
        };
        let Some(pending) = self.load(store, &scope, key).await? else {
            return Ok(false);
        };
        if store
            .compare_and_swap(
                &pending.key,
                pending.version,
                &encode(&pending.ticket)?,
                None,
            )
            .await?
            != CasResult::Ok
        {
            return Ok(false);
        }
        self.register_scope(store, &scope).await?;
        Ok(true)
    }

    /// Dereference a scoped hint again before use; scanned payloads can be stale.
    /// A corrupt or cross-scope hint is refused, never used to redirect a repair.
    pub async fn load(
        &self,
        store: &dyn StateStore,
        scope: &RepairScope,
        canonical: &str,
    ) -> Result<Option<PendingRepair>, StateError> {
        validate_scope(scope)?;
        let prefix = format!("{}:{}:{}:", scope.namespace, scope.tenant, self.kind);
        let id = canonical
            .strip_prefix(&prefix)
            .ok_or_else(|| StateError::Backend("repair ticket scope mismatch".into()))?;
        Uuid::parse_str(id)
            .map_err(|_| StateError::Backend("invalid repair ticket identity".into()))?;
        let key = StateKey::new(
            scope.namespace.as_str(),
            scope.tenant.as_str(),
            self.kind.clone(),
            id,
        );
        let Some((raw, version)) = store.get_versioned(&key).await? else {
            return Ok(None);
        };
        let ticket: RepairTicket = serde_json::from_str(&raw)
            .map_err(|error| StateError::Serialization(error.to_string()))?;
        if self.ticket_key(&ticket) != key {
            return Err(StateError::Backend(
                "repair ticket identity mismatch".into(),
            ));
        }
        Ok(Some(PendingRepair {
            ticket,
            key,
            version,
        }))
    }

    /// Only acknowledge after the domain confirms its required repairs. A failed
    /// or uncertain ACK can safely repeat; a later mutation has a different UUID.
    pub async fn acknowledge(
        &self,
        store: &dyn StateStore,
        pending: &PendingRepair,
    ) -> Result<bool, StateError> {
        if pending.key.kind != self.kind {
            return Err(StateError::Backend(
                "repair acknowledgement domain mismatch".into(),
            ));
        }
        store
            .compare_and_delete(&pending.key, pending.version)
            .await
    }

    /// Retire an empty scope, then recheck discovery after deletion. Producers
    /// register *after* writing tickets, so either their registration wins later
    /// or this recheck restores it. The recheck also closes catalog-version ABA.
    pub async fn retire_empty_scope(
        &self,
        store: &dyn StateStore,
        scope: &RepairScope,
    ) -> Result<bool, StateError> {
        if !self.scope_looks_empty(store, scope).await? {
            return Ok(false);
        }
        let key = self.scope_key(scope)?;
        if let Some((_, version)) = store.get_versioned(&key).await? {
            match store.compare_and_delete(&key, version).await {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(error) => {
                    self.register_scope(store, scope).await?;
                    return Err(error);
                }
            }
        }
        match self.scope_looks_empty(store, scope).await {
            Ok(true) => Ok(true),
            Ok(false) => {
                self.register_scope(store, scope).await?;
                Ok(false)
            }
            Err(error) => {
                // Uncertain emptiness must not hide a potentially active scope.
                self.register_scope(store, scope).await?;
                Err(error)
            }
        }
    }

    async fn scope_looks_empty(
        &self,
        store: &dyn StateStore,
        scope: &RepairScope,
    ) -> Result<bool, StateError> {
        let page = self.pending_page(store, scope, None, 1).await?;
        Ok(page.entries.is_empty() && page.next_cursor.is_none() && !page.index_migration)
    }
}

fn encode(value: &impl Serialize) -> Result<String, StateError> {
    serde_json::to_string(value).map_err(|error| StateError::Serialization(error.to_string()))
}

fn validate_scope(scope: &RepairScope) -> Result<(), StateError> {
    if [&scope.namespace, &scope.tenant]
        .into_iter()
        .any(|part| part.is_empty() || part.contains(':'))
    {
        return Err(StateError::Backend("invalid repair scope".into()));
    }
    Ok(())
}
