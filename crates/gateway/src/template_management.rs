//! Template and template profile CRUD methods on [`Gateway`].
//!
//! Extracted from the main gateway module to keep `gateway.rs` focused on
//! dispatch orchestration.

use std::collections::HashMap;

use acteon_state::KeyKind;

use crate::error::GatewayError;
use crate::gateway::Gateway;

impl Gateway {
    pub(crate) async fn install_template_sync_snapshot(
        &self,
        template_rows: Vec<(String, String)>,
        profile_rows: Vec<(String, String)>,
        ticket: crate::sync_state::SyncTicket,
    ) -> Result<usize, GatewayError> {
        let mut templates = HashMap::new();
        let mut profiles = HashMap::new();
        let mut count = 0;
        for (_, raw) in template_rows {
            if let Ok(template) = serde_json::from_str::<acteon_core::Template>(&raw) {
                templates
                    .entry((template.namespace.clone(), template.tenant.clone()))
                    .or_insert_with(HashMap::new)
                    .insert(template.name.clone(), template);
                count += 1;
            }
        }
        for (_, raw) in profile_rows {
            if let Ok(profile) = serde_json::from_str::<acteon_core::TemplateProfile>(&raw) {
                profiles
                    .entry((profile.namespace.clone(), profile.tenant.clone()))
                    .or_insert_with(HashMap::new)
                    .insert(profile.name.clone(), profile);
                count += 1;
            }
        }
        let installed = self
            .configuration
            .templates
            .install(
                self.state.as_ref(),
                ticket,
                crate::sync_state::TemplateCatalog {
                    templates,
                    profiles,
                },
            )
            .await?;
        Ok(if installed {
            count
        } else {
            self.template_cache_size()
        })
    }

    /// Return a flat snapshot of the current in-memory templates.
    ///
    /// Keyed by `"namespace:tenant:name"` for backward compatibility with
    /// CRUD handlers. **Not** used on the hot dispatch path.
    pub fn templates(&self) -> HashMap<String, acteon_core::Template> {
        self.configuration
            .templates
            .read()
            .templates
            .iter()
            .flat_map(|((ns, t), inner)| {
                inner
                    .iter()
                    .map(move |(name, tpl)| (format!("{ns}:{t}:{name}"), tpl.clone()))
            })
            .collect()
    }

    /// Add or replace an authoritative local template. It survives distributed
    /// refreshes and overrides the same scoped name without changing persistence.
    pub fn set_template(&self, template: acteon_core::Template) {
        let scope = (template.namespace.clone(), template.tenant.clone());
        self.configuration.templates.edit_local(|catalog| {
            catalog
                .templates
                .entry(scope)
                .or_default()
                .insert(template.name.clone(), template);
        });
    }

    /// Remove a local template by scope and name, revealing any durable definition.
    pub fn remove_template(
        &self,
        namespace: &str,
        tenant: &str,
        name: &str,
    ) -> Option<acteon_core::Template> {
        let scope = (namespace.to_owned(), tenant.to_owned());
        self.configuration.templates.edit_local(|catalog| {
            let guard = &mut catalog.templates;
            let inner = guard.get_mut(&scope)?;
            let removed = inner.remove(name);
            if inner.is_empty() {
                guard.remove(&scope);
            }
            removed
        })
    }

    /// Check whether a template exists in a given scope — O(1).
    pub fn template_exists(&self, namespace: &str, tenant: &str, name: &str) -> bool {
        let scope = (namespace.to_owned(), tenant.to_owned());
        self.configuration
            .templates
            .read()
            .templates
            .get(&scope)
            .is_some_and(|inner| inner.contains_key(name))
    }

    /// Return a flat snapshot of the current in-memory template profiles.
    ///
    /// Keyed by `"namespace:tenant:name"` for backward compatibility with
    /// CRUD handlers. **Not** used on the hot dispatch path.
    pub fn template_profiles(&self) -> HashMap<String, acteon_core::TemplateProfile> {
        self.configuration
            .templates
            .read()
            .profiles
            .iter()
            .flat_map(|((ns, t), inner)| {
                inner
                    .iter()
                    .map(move |(name, prof)| (format!("{ns}:{t}:{name}"), prof.clone()))
            })
            .collect()
    }

    /// Return all template profiles for a `(namespace, tenant)` scope — O(1).
    pub fn template_profiles_for_scope(
        &self,
        namespace: &str,
        tenant: &str,
    ) -> HashMap<String, acteon_core::TemplateProfile> {
        let scope = (namespace.to_owned(), tenant.to_owned());
        self.configuration
            .templates
            .read()
            .profiles
            .get(&scope)
            .cloned()
            .unwrap_or_default()
    }

    /// Look up a single template profile by scope and name — O(1).
    pub fn template_profile_by_scope(
        &self,
        namespace: &str,
        tenant: &str,
        name: &str,
    ) -> Option<acteon_core::TemplateProfile> {
        let scope = (namespace.to_owned(), tenant.to_owned());
        self.configuration
            .templates
            .read()
            .profiles
            .get(&scope)
            .and_then(|inner| inner.get(name).cloned())
    }

    /// Add or replace an authoritative local profile. It survives distributed
    /// refreshes and overrides the same scoped name without changing persistence.
    pub fn set_template_profile(&self, profile: acteon_core::TemplateProfile) {
        let scope = (profile.namespace.clone(), profile.tenant.clone());
        self.configuration.templates.edit_local(|catalog| {
            catalog
                .profiles
                .entry(scope)
                .or_default()
                .insert(profile.name.clone(), profile);
        });
    }

    /// Remove a local profile by scope and name, revealing any durable definition.
    pub fn remove_template_profile(
        &self,
        namespace: &str,
        tenant: &str,
        name: &str,
    ) -> Option<acteon_core::TemplateProfile> {
        let scope = (namespace.to_owned(), tenant.to_owned());
        self.configuration.templates.edit_local(|catalog| {
            let guard = &mut catalog.profiles;
            let inner = guard.get_mut(&scope)?;
            let removed = inner.remove(name);
            if inner.is_empty() {
                guard.remove(&scope);
            }
            removed
        })
    }

    /// Get scoped templates for a namespace + tenant pair — O(1).
    pub fn templates_for_scope(
        &self,
        namespace: &str,
        tenant: &str,
    ) -> HashMap<String, acteon_core::Template> {
        let scope = (namespace.to_owned(), tenant.to_owned());
        self.configuration
            .templates
            .read()
            .templates
            .get(&scope)
            .cloned()
            .unwrap_or_default()
    }

    /// Reload all templates and profiles from the state store into memory.
    ///
    /// Used by the background sync task to keep multi-node deployments
    /// consistent. Returns the total number of items synced.
    ///
    // The poll still happens at `template_sync_interval` (default 30 s), but a
    // sync-version gate (see `acteon_state::sync_version`) makes the common
    // "nothing changed" tick an O(1) counter read instead of a full-keyspace
    // scan: template CRUD bumps the `Templates` version, and this sync only
    // rescans when the version moved (or on a periodic reconcile). A true
    // push mechanism (Redis pub/sub, Postgres LISTEN/NOTIFY, DynamoDB Streams)
    // would further cut propagation latency below the poll interval, but the
    // gate already removes the per-tick full-keyspace scan that dominated cost.
    pub async fn sync_templates_from_store(&self) -> Result<usize, GatewayError> {
        let Some(ticket) = self
            .configuration
            .templates
            .begin_sync(self.state.as_ref(), false)
            .await?
        else {
            return Ok(self.template_cache_size());
        };
        let template_rows = self
            .scan_kind_bounded_for_refresh(KeyKind::Template)
            .await?;
        let profile_rows = self
            .scan_kind_bounded_for_refresh(KeyKind::TemplateProfile)
            .await?;
        self.install_template_sync_snapshot(template_rows, profile_rows, ticket)
            .await
    }

    fn template_cache_size(&self) -> usize {
        let catalog = self.configuration.templates.read();
        catalog.templates.values().map(HashMap::len).sum::<usize>()
            + catalog.profiles.values().map(HashMap::len).sum::<usize>()
    }

    /// Read a profile and its scoped templates from the same configuration
    /// revision. Rendering callers should use this instead of separate lookups.
    pub fn template_render_snapshot(
        &self,
        namespace: &str,
        tenant: &str,
        name: &str,
    ) -> Option<(
        acteon_core::TemplateProfile,
        HashMap<String, acteon_core::Template>,
    )> {
        let scope = (namespace.to_owned(), tenant.to_owned());
        let catalog = self.configuration.templates.read();
        let profile = catalog.profiles.get(&scope)?.get(name)?.clone();
        let templates = catalog.templates.get(&scope).cloned().unwrap_or_default();
        Some((profile, templates))
    }
}
