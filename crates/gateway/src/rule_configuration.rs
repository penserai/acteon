//! Immutable policy snapshots with ordered publication. Locks protect only an
//! Arc swap or an in-memory toggle; evaluation and file parsing hold no lock.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use acteon_rules::{RuleEngine, RuleFrontend};

use crate::GatewayError;

pub(crate) struct RuleConfiguration {
    issued: AtomicU64,
    current: parking_lot::RwLock<(u64, Arc<RuleEngine>)>,
}

impl RuleConfiguration {
    pub(crate) fn new(engine: RuleEngine) -> Self {
        Self {
            issued: AtomicU64::new(0),
            current: parking_lot::RwLock::new((0, Arc::new(engine))),
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<RuleEngine> {
        Arc::clone(&self.current.read().1)
    }

    fn reserve(&self) -> u64 {
        self.issued.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn publish(&self, generation: u64, engine: RuleEngine) -> Result<(), GatewayError> {
        let mut current = self.current.write();
        if generation < current.0 {
            return Err(GatewayError::Configuration(
                "rule reload superseded by a newer successful update".into(),
            ));
        }
        *current = (generation, Arc::new(engine));
        Ok(())
    }

    pub(crate) fn replace(&self, rules: Vec<acteon_rules::Rule>) {
        let generation = self.reserve();
        // Keep the longstanding infallible facade. A concurrently superseded
        // direct replacement leaves the newer successful update installed.
        let _ = self.publish(generation, RuleEngine::new(rules));
    }

    pub(crate) fn set_enabled(&self, name: &str, enabled: bool) -> bool {
        let mut current = self.current.write();
        let mut engine = RuleEngine::new(current.1.rules().to_vec());
        let found = if enabled {
            engine.enable_rule(name)
        } else {
            engine.disable_rule(name)
        };
        if found {
            *current = (self.reserve(), Arc::new(engine));
        }
        found
    }

    fn load(
        &self,
        generation: u64,
        path: &Path,
        frontends: &[&dyn RuleFrontend],
    ) -> Result<usize, GatewayError> {
        let mut engine = RuleEngine::new(vec![]);
        let count = engine
            .load_directory(path, frontends)
            .map_err(|e| GatewayError::Configuration(e.to_string()))?;
        self.publish(generation, engine)?;
        Ok(count)
    }

    pub(crate) fn load_sync(
        &self,
        path: &Path,
        frontends: &[&dyn RuleFrontend],
    ) -> Result<usize, GatewayError> {
        self.load(self.reserve(), path, frontends)
    }

    pub(crate) async fn load_owned(
        self: &Arc<Self>,
        path: PathBuf,
        frontends: Vec<Arc<dyn RuleFrontend>>,
    ) -> Result<usize, GatewayError> {
        // Reserve before scheduling blocking work, so thread scheduling cannot
        // turn an older request into a newer publication. Failed loads publish
        // nothing; the latest successful request wins.
        let generation = self.reserve();
        let configuration = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&dyn RuleFrontend> = frontends.iter().map(AsRef::as_ref).collect();
            configuration.load(generation, &path, &refs)
        })
        .await
        .map_err(|e| GatewayError::Configuration(format!("rule loader task failed: {e}")))?
    }
}
