//! Static template / profile loader with hot-reload support.
//!
//! Mirrors [`crate::quotas_loader`]: a single TOML manifest declares
//! `[[templates]]` and `[[profiles]]` arrays, each entry gets a
//! deterministic `UUIDv5` ID derived from (namespace, tenant, name),
//! records are tagged with `_source = "toml"`, and reconciles
//! diff-prune only their own records so API-managed templates are
//! left alone.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use acteon_core::{Template, TemplateProfile, TemplateProfileField};
use acteon_gateway::Gateway;
use acteon_state::StateStore;
use chrono::Utc;
use serde::Deserialize;
use tokio::sync::Notify;
use uuid::Uuid;

pub const SOURCE_LABEL_KEY: &str = "_source";
pub const SOURCE_LABEL_TOML: &str = "toml";

/// Project-specific namespace for deterministic template IDs. Same
/// fixed-once-forever rule as `quotas_loader::QUOTA_NS`.
const TEMPLATE_NS: Uuid = Uuid::from_u128(0x8a_4e_d1_2c_d2_6a_4b_70_b6_31_2c_42_06_91_8c_d9);
const PROFILE_NS: Uuid = Uuid::from_u128(0x91_c0_3f_88_e4_4b_4f_92_a7_28_4d_5c_e3_30_5b_a2);

/// `AppState` handle for static template administration.
#[derive(Clone)]
pub struct StaticTemplatesHandle {
    pub path: PathBuf,
    pub nudge: Arc<Notify>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticTemplateEntry {
    pub namespace: String,
    pub tenant: String,
    pub name: String,
    /// Inline `MiniJinja` template content. For larger payloads use
    /// `content_file = "path/to/template.jinja"` instead.
    #[serde(default)]
    pub content: Option<String>,
    /// Path to a `.jinja` file (relative to the manifest's directory)
    /// whose contents become this template's body. Mutually exclusive
    /// with `content`.
    #[serde(default)]
    pub content_file: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticProfileEntry {
    pub namespace: String,
    pub tenant: String,
    pub name: String,
    pub fields: HashMap<String, TemplateProfileField>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticTemplateFile {
    #[serde(default)]
    pub templates: Vec<StaticTemplateEntry>,
    #[serde(default)]
    pub profiles: Vec<StaticProfileEntry>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ReconcileReport {
    pub templates_upserted: usize,
    pub templates_deleted: usize,
    pub profiles_upserted: usize,
    pub profiles_deleted: usize,
    pub skipped: usize,
}

fn derive_template_id(namespace: &str, tenant: &str, name: &str) -> String {
    let key = format!("{namespace}|{tenant}|{name}");
    Uuid::new_v5(&TEMPLATE_NS, key.as_bytes()).to_string()
}

fn derive_profile_id(namespace: &str, tenant: &str, name: &str) -> String {
    let key = format!("{namespace}|{tenant}|{name}");
    Uuid::new_v5(&PROFILE_NS, key.as_bytes()).to_string()
}

fn read_confined_content_file(manifest_dir: &Path, file: &str) -> Result<String, String> {
    let rel = Path::new(file);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(format!(
            "content_file {file:?} must be a relative path within the manifest directory"
        ));
    }
    let canonical_dir = std::fs::canonicalize(manifest_dir).map_err(|e| {
        format!(
            "canonicalize manifest directory {}: {e}",
            manifest_dir.display()
        )
    })?;
    let joined = manifest_dir.join(rel);
    let canonical_path = std::fs::canonicalize(&joined)
        .map_err(|e| format!("read content_file {}: {e}", joined.display()))?;
    if !canonical_path.starts_with(&canonical_dir) {
        return Err(format!(
            "content_file {file:?} resolves outside the manifest directory"
        ));
    }
    let meta = std::fs::metadata(&canonical_path)
        .map_err(|e| format!("stat content_file {}: {e}", canonical_path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "content_file {file:?} must refer to a regular file"
        ));
    }
    // Bound read size to 512 KiB (matching `validate_template_content`).
    if meta.len() > 512 * 1024 {
        return Err(format!(
            "content_file {file:?} exceeds maximum template size of 524288 bytes"
        ));
    }
    std::fs::read_to_string(&canonical_path)
        .map_err(|e| format!("read content_file {}: {e}", canonical_path.display()))
}

fn entry_to_template(entry: StaticTemplateEntry, manifest_dir: &Path) -> Result<Template, String> {
    let content = match (entry.content.as_deref(), entry.content_file.as_deref()) {
        (Some(c), None) => c.to_string(),
        (None, Some(file)) => read_confined_content_file(manifest_dir, file)?,
        (Some(_), Some(_)) => {
            return Err(format!(
                "template {:?}: set either `content` or `content_file`, not both",
                entry.name
            ));
        }
        (None, None) => {
            return Err(format!(
                "template {:?}: missing `content` or `content_file`",
                entry.name
            ));
        }
    };
    acteon_core::validate_template_name(&entry.name)?;
    acteon_core::validate_template_content(&content)?;
    crate::api::templates::validate_template_syntax(&content)?;
    let mut labels = entry.labels;
    labels.insert(SOURCE_LABEL_KEY.into(), SOURCE_LABEL_TOML.into());
    let now = Utc::now();
    Ok(Template {
        id: derive_template_id(&entry.namespace, &entry.tenant, &entry.name),
        name: entry.name,
        namespace: entry.namespace,
        tenant: entry.tenant,
        content,
        description: entry.description,
        created_at: now,
        updated_at: now,
        labels,
    })
}

fn entry_to_profile(entry: StaticProfileEntry) -> Result<TemplateProfile, String> {
    acteon_core::validate_template_name(&entry.name)?;
    crate::api::templates::validate_profile_fields(&entry.fields)?;
    let mut labels = entry.labels;
    labels.insert(SOURCE_LABEL_KEY.into(), SOURCE_LABEL_TOML.into());
    let now = Utc::now();
    Ok(TemplateProfile {
        id: derive_profile_id(&entry.namespace, &entry.tenant, &entry.name),
        name: entry.name,
        namespace: entry.namespace,
        tenant: entry.tenant,
        fields: entry.fields,
        description: entry.description,
        created_at: now,
        updated_at: now,
        labels,
    })
}

pub async fn reload_from_file(
    path: &Path,
    gateway: &Arc<Gateway>,
    state: &Arc<dyn StateStore>,
) -> Result<ReconcileReport, String> {
    let contents = std::fs::read_to_string(path)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    reload_contents(
        &contents,
        path.parent().unwrap_or(Path::new(".")),
        gateway,
        state,
    )
    .await
    .map_err(|error| format!("{}: {error}", path.display()))
}

async fn reload_contents(
    contents: &str,
    manifest_dir: &Path,
    gateway: &Arc<Gateway>,
    state: &Arc<dyn StateStore>,
) -> Result<ReconcileReport, String> {
    let parsed: StaticTemplateFile =
        toml::from_str(contents).map_err(|error| format!("parse: {error}"))?;
    let templates = parsed
        .templates
        .into_iter()
        .map(|entry| entry_to_template(entry, manifest_dir))
        .collect::<Result<Vec<_>, _>>()?;
    let profiles = parsed
        .profiles
        .into_iter()
        .map(entry_to_profile)
        .collect::<Result<Vec<_>, _>>()?;
    let report =
        acteon_state::templates::publish_static_manifest(state.as_ref(), &templates, &profiles)
            .await
            .map_err(|error| error.to_string())?;
    crate::api::templates::refresh_catalog(gateway).await;
    Ok(ReconcileReport {
        templates_upserted: report.templates_upserted,
        templates_deleted: report.templates_deleted,
        profiles_upserted: report.profiles_upserted,
        profiles_deleted: report.profiles_deleted,
        skipped: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_manifests_preserve_the_entire_published_catalog() {
        let state: Arc<dyn StateStore> = Arc::new(acteon_state_memory::MemoryStateStore::new());
        let gateway = Arc::new(
            acteon_gateway::GatewayBuilder::new()
                .state(state.clone())
                .lock(Arc::new(acteon_state_memory::MemoryDistributedLock::new()))
                .build()
                .unwrap(),
        );
        let original = r#"
            [[templates]]
            namespace = "n"
            tenant = "t"
            name = "original"
            content = "original"
            [[profiles]]
            namespace = "n"
            tenant = "t"
            name = "profile"
            fields = { body = { "$ref" = "original" } }
        "#;
        reload_contents(original, Path::new("."), &gateway, &state)
            .await
            .unwrap();
        let revision =
            acteon_state::read_sync_version(state.as_ref(), acteon_state::SyncDomain::Templates)
                .await
                .unwrap();
        let valid_prefix = r#"
            [[templates]]
            namespace = "n"
            tenant = "t"
            name = "replacement"
            content = "replacement"
        "#;
        let invalid_entries = [
            "[[templates]]\nnamespace='n'\ntenant='t'\nname='bad'\ncontent_file='missing-directory/template.jinja'",
            "[[templates]]\nnamespace='n'\ntenant='t'\nname='bad'\ncontent='{% unknown_statement %}'",
            "[[templates]]\nnamespace='n'\ntenant='t'\nname='bad'\ncontent='ok'\nmisspelled=true",
            "[[profiles]]\nnamespace='n'\ntenant='t'\nname='bad'\nfields={body={'$ref'='missing'}}",
            "[[profiles]]\nnamespace='n'\ntenant='t'\nname='bad'\nfields={body='{% unknown_statement %}'}",
        ];
        let mut invalid = invalid_entries
            .into_iter()
            .map(|entry| format!("{valid_prefix}\n{entry}"))
            .collect::<Vec<_>>();
        invalid.push(format!("unknown_root=true\n{valid_prefix}"));
        for manifest in invalid {
            assert!(
                reload_contents(&manifest, Path::new("."), &gateway, &state)
                    .await
                    .is_err(),
                "{manifest}"
            );
            assert_eq!(
                acteon_state::read_sync_version(
                    state.as_ref(),
                    acteon_state::SyncDomain::Templates,
                )
                .await
                .unwrap(),
                revision
            );
            assert!(gateway.template_exists("n", "t", "original"));
            assert!(!gateway.template_exists("n", "t", "replacement"));
            assert_eq!(gateway.template_profiles_for_scope("n", "t").len(), 1);
            assert!(
                acteon_state::templates::load::<Template>(
                    state.as_ref(),
                    &derive_template_id("n", "t", "original"),
                )
                .await
                .unwrap()
                .is_some()
            );
            assert!(
                acteon_state::templates::load::<Template>(
                    state.as_ref(),
                    &derive_template_id("n", "t", "replacement"),
                )
                .await
                .unwrap()
                .is_none()
            );
        }
    }

    #[test]
    fn ids_are_deterministic_and_orthogonal() {
        let t = derive_template_id("ns", "t", "name");
        assert_eq!(t, derive_template_id("ns", "t", "name"));
        assert_ne!(t, derive_template_id("ns2", "t", "name"));
        assert_ne!(t, derive_template_id("ns", "t", "name2"));

        let p = derive_profile_id("ns", "t", "name");
        assert_ne!(t, p, "template and profile namespaces must differ");
    }

    #[test]
    fn parse_manifest() {
        let src = r#"
            [[templates]]
            namespace = "n"
            tenant = "t"
            name = "greet"
            content = "Hello {{ user }}"

            [[profiles]]
            namespace = "n"
            tenant = "t"
            name = "welcome"
            fields = { subject = "Hi {{ user }}", body = { "$ref" = "greet" } }
        "#;
        let parsed: StaticTemplateFile = toml::from_str(src).unwrap();
        assert_eq!(parsed.templates.len(), 1);
        assert_eq!(parsed.profiles.len(), 1);
        let prof = &parsed.profiles[0];
        assert!(matches!(
            prof.fields.get("subject"),
            Some(TemplateProfileField::Inline(_))
        ));
        assert!(matches!(
            prof.fields.get("body"),
            Some(TemplateProfileField::Ref { .. })
        ));
    }

    #[test]
    fn entry_to_template_inline_content() {
        let entry = StaticTemplateEntry {
            namespace: "n".into(),
            tenant: "t".into(),
            name: "g".into(),
            content: Some("Hi".into()),
            content_file: None,
            description: None,
            labels: HashMap::new(),
        };
        let tpl = entry_to_template(entry, Path::new(".")).unwrap();
        assert_eq!(tpl.content, "Hi");
        assert_eq!(
            tpl.labels.get(SOURCE_LABEL_KEY),
            Some(&SOURCE_LABEL_TOML.to_string())
        );
    }

    #[test]
    fn entry_to_template_rejects_both_or_neither() {
        let neither = StaticTemplateEntry {
            namespace: "n".into(),
            tenant: "t".into(),
            name: "g".into(),
            content: None,
            content_file: None,
            description: None,
            labels: HashMap::new(),
        };
        assert!(entry_to_template(neither, Path::new(".")).is_err());

        let both = StaticTemplateEntry {
            namespace: "n".into(),
            tenant: "t".into(),
            name: "g".into(),
            content: Some("inline".into()),
            content_file: Some("file.jinja".into()),
            description: None,
            labels: HashMap::new(),
        };
        assert!(entry_to_template(both, Path::new(".")).is_err());
    }

    #[test]
    fn entry_to_template_rejects_path_traversal_and_absolute_paths() {
        let dir = std::env::temp_dir().join(format!("acteon-tpl-loader-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = |file: &str| StaticTemplateEntry {
            namespace: "n".into(),
            tenant: "t".into(),
            name: "g".into(),
            content: None,
            content_file: Some(file.into()),
            description: None,
            labels: HashMap::new(),
        };

        assert!(entry_to_template(entry("../secret.txt"), &dir).is_err());
        assert!(entry_to_template(entry("/etc/passwd"), &dir).is_err());

        // Legitimate relative file inside manifest_dir succeeds.
        std::fs::write(dir.join("ok.jinja"), "Hello {{ name }}").unwrap();
        let tpl = entry_to_template(entry("ok.jinja"), &dir).unwrap();
        assert_eq!(tpl.content, "Hello {{ name }}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
