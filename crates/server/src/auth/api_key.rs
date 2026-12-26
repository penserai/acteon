use std::collections::HashMap;

use sha2::{Digest, Sha256};

use super::config::{ApiKeyConfig, Grant};
use super::crypto::ExposeSecret;
use super::identity::CallerIdentity;
use super::role::Role;

/// An entry in the API key lookup table.
#[derive(Debug, Clone)]
pub struct ApiKeyEntry {
    pub scope: acteon_core::TenantContext,
    pub name: String,
    pub authority_id: Option<String>,
    pub principal: Option<acteon_core::PrincipalIdentity>,
    pub role: Role,
    pub grants: Vec<Grant>,
}

/// SHA-256 hex digest of the empty string; rejecting this prevents
/// misconfigured empty API keys from authenticating every blank header.
const EMPTY_STRING_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Build an in-memory lookup from `sha256_hex(raw_key) -> ApiKeyEntry`.
///
/// The config stores pre-computed SHA-256 hashes of the raw keys.
pub fn build_api_key_table(
    configs: &[ApiKeyConfig],
) -> Result<HashMap<String, ApiKeyEntry>, String> {
    let mut map = HashMap::new();
    for cfg in configs {
        super::validate_tenant_context(&cfg.scope, &cfg.grants)?;
        let role = Role::from_str_loose(&cfg.role)
            .ok_or_else(|| format!("invalid role for API key '{}'", cfg.name))?;
        let hash = cfg.key_hash.expose_secret();
        if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!(
                "invalid key_hash for API key '{}': expected 64 lowercase hex SHA-256 characters",
                cfg.name
            ));
        }
        if hash == EMPTY_STRING_SHA256 {
            return Err(format!(
                "invalid key_hash for API key '{}': hash of empty string is not allowed",
                cfg.name
            ));
        }
        if map.contains_key(hash) {
            return Err("duplicate API key hash".into());
        }
        map.insert(
            hash.to_string(),
            ApiKeyEntry {
                scope: cfg.scope.clone(),
                name: cfg.name.clone(),
                authority_id: cfg.authority_id.clone(),
                principal: cfg.principal.clone(),
                role,
                grants: cfg.grants.clone(),
            },
        );
    }
    Ok(map)
}

/// Hash a raw API key to the lookup format (lowercase hex SHA-256).
pub fn hash_api_key(raw_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_key.as_bytes());
    hex::encode(hasher.finalize())
}

/// Look up an API key and return a `CallerIdentity` if found.
#[allow(clippy::implicit_hasher)]
pub fn authenticate_api_key(
    raw_key: &str,
    table: &HashMap<String, ApiKeyEntry>,
) -> Option<CallerIdentity> {
    authenticate_api_key_bound(raw_key, table).map(|(identity, _)| identity)
}

#[allow(clippy::implicit_hasher)]
pub(super) fn authenticate_api_key_bound(
    raw_key: &str,
    table: &HashMap<String, ApiKeyEntry>,
) -> Option<(
    CallerIdentity,
    Option<super::enrollment::AuthenticatedCredential>,
)> {
    let hash = hash_api_key(raw_key);
    let entry = table.get(&hash)?;
    let identity = CallerIdentity {
        scope: entry.scope.clone(),
        id: entry.name.clone(),
        principal: entry.principal.clone(),
        role: entry.role,
        grants: entry.grants.clone(),
        auth_method: "api_key".to_owned(),
    };
    let binding = super::enrollment::AuthenticatedCredential::from_identity(
        entry.authority_id.as_deref(),
        &identity,
    )
    .ok()?;
    Some((identity, binding))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::crypto::SecretString;

    fn make_key_config(hash: &str) -> ApiKeyConfig {
        ApiKeyConfig {
            name: "test-key".to_owned(),
            key_hash: SecretString::new(hash.to_owned().into()),
            role: "operator".to_owned(),
            scope: acteon_core::TenantContext::new("ns", "t1"),
            authority_id: None,
            principal: None,
            grants: vec![Grant {
                tenants: vec!["t1".to_owned()],
                namespaces: vec!["ns".to_owned()],
                providers: vec!["*".to_owned()],
                actions: vec!["*".to_owned()],
                agent_id: None,
            }],
        }
    }

    #[test]
    fn build_api_key_table_rejects_malformed_and_empty_hashes() {
        assert!(build_api_key_table(&[make_key_config("short")]).is_err());
        assert!(build_api_key_table(&[make_key_config(&"A".repeat(64))]).is_err());
        assert!(build_api_key_table(&[make_key_config(&"g".repeat(64))]).is_err());
        assert!(build_api_key_table(&[make_key_config(&hash_api_key(""))]).is_err());
        assert!(build_api_key_table(&[make_key_config(&hash_api_key("valid-secret"))]).is_ok());
    }
}
