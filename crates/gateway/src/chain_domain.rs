//! Mutable chain configuration and immutable-definition cache ownership.
//!
//! The gateway remains the public facade, while this component keeps the
//! configuration/index/cache invariants together. Execution and recovery code
//! no longer mutate independent maps that can drift from one another.

use std::collections::HashMap;
use std::sync::Arc;

use acteon_core::ChainConfig;

use crate::gateway::PinnedConfigCache;

pub(crate) struct ChainDomain {
    configurations: parking_lot::RwLock<HashMap<String, ChainConfig>>,
    step_indices: parking_lot::RwLock<HashMap<String, HashMap<String, usize>>>,
    pinned_definitions: parking_lot::RwLock<PinnedConfigCache>,
}

impl ChainDomain {
    pub(crate) fn new(
        configurations: HashMap<String, ChainConfig>,
        step_indices: HashMap<String, HashMap<String, usize>>,
    ) -> Self {
        Self {
            configurations: parking_lot::RwLock::new(configurations),
            step_indices: parking_lot::RwLock::new(step_indices),
            pinned_definitions: parking_lot::RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn list(&self) -> Vec<ChainConfig> {
        self.configurations.read().values().cloned().collect()
    }

    pub(crate) fn get(&self, name: &str) -> Option<ChainConfig> {
        self.configurations.read().get(name).cloned()
    }

    pub(crate) fn current_versions(&self) -> HashMap<String, u64> {
        self.configurations
            .read()
            .iter()
            .map(|(name, config)| (name.clone(), config.version))
            .collect()
    }

    pub(crate) fn definitions(&self) -> std::collections::BTreeMap<String, ChainConfig> {
        self.configurations
            .read()
            .iter()
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect()
    }

    pub(crate) fn set(&self, mut config: ChainConfig) -> Result<(), Vec<String>> {
        let errors = config.validate();
        if !errors.is_empty() {
            return Err(errors);
        }
        let name = config.name.clone();
        let mut configurations = self.configurations.write();
        if let Some(existing) = configurations.get(&name) {
            config.version = config.version.max(existing.version + 1);
        }
        let step_index = config.step_index_map();
        let previous = configurations.insert(name.clone(), config);
        let graph_errors = acteon_core::validate_chain_graph(&configurations);
        if !graph_errors.is_empty() {
            match previous {
                Some(previous) => configurations.insert(name, previous),
                None => configurations.remove(&name),
            };
            return Err(graph_errors);
        }
        self.step_indices.write().insert(name, step_index);
        Ok(())
    }

    pub(crate) fn remove(&self, name: &str) -> Result<Option<ChainConfig>, Vec<String>> {
        let mut configurations = self.configurations.write();
        let Some(removed) = configurations.remove(name) else {
            return Ok(None);
        };
        let graph_errors = acteon_core::validate_chain_graph(&configurations);
        if !graph_errors.is_empty() {
            configurations.insert(name.to_owned(), removed);
            return Err(graph_errors);
        }
        self.step_indices.write().remove(name);
        Ok(Some(removed))
    }

    pub(crate) fn pinned(&self, key: &(String, String, String, u64)) -> Option<Arc<ChainConfig>> {
        self.pinned_definitions.read().get(key).cloned()
    }

    pub(crate) fn cache_pinned(
        &self,
        key: (String, String, String, u64),
        config: Arc<ChainConfig>,
        max_entries: usize,
    ) {
        let mut cache = self.pinned_definitions.write();
        if cache.len() >= max_entries {
            cache.clear();
        }
        cache.insert(key, config);
    }

    pub(crate) fn remove_pinned(&self, key: &(String, String, String, u64)) {
        self.pinned_definitions.write().remove(key);
    }
}
