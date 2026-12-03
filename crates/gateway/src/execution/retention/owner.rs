//! Minimal owner adapter for the shared expiry handoff protocol.

use acteon_core::{ChainState, WorkflowExecution, execution_history::HistoryRetention};
use acteon_state::{KeyKind, StateKey};
use serde::Serialize;

pub(super) trait RetentionOwner: Clone + Serialize + Send + Sync {
    fn key(&self) -> StateKey;
    fn can_expire(&self) -> bool;
    fn marker(&self) -> Option<&HistoryRetention>;
    fn marker_mut(&mut self) -> Option<&mut HistoryRetention>;
    fn version(&self) -> Option<u64>;
    fn set_version(&mut self, version: u64);
}

impl RetentionOwner for ChainState {
    fn key(&self) -> StateKey {
        StateKey::new(
            self.namespace.as_str(),
            self.tenant.as_str(),
            KeyKind::Chain,
            &self.chain_id,
        )
    }
    fn can_expire(&self) -> bool {
        !self.status.is_active() && self.dispatch_receipt_id.is_none()
    }
    fn marker(&self) -> Option<&HistoryRetention> {
        self.history_retention.as_ref()
    }
    fn marker_mut(&mut self) -> Option<&mut HistoryRetention> {
        self.history_retention.as_mut()
    }
    fn version(&self) -> Option<u64> {
        self.state_version
    }
    fn set_version(&mut self, version: u64) {
        self.state_version = Some(version);
    }
}

impl RetentionOwner for WorkflowExecution {
    fn key(&self) -> StateKey {
        StateKey::new(
            &*self.namespace,
            &*self.tenant,
            KeyKind::Custom(crate::workflow::WORKFLOW_EXEC_KIND.into()),
            &self.execution_id,
        )
    }
    fn can_expire(&self) -> bool {
        !self.status.is_active() && !self.close_pending
    }
    fn marker(&self) -> Option<&HistoryRetention> {
        self.history_retention.as_ref()
    }
    fn marker_mut(&mut self) -> Option<&mut HistoryRetention> {
        self.history_retention.as_mut()
    }
    fn version(&self) -> Option<u64> {
        self.state_version
    }
    fn set_version(&mut self, version: u64) {
        self.state_version = Some(version);
    }
}
