//! Authentication provider and action-signing verifier setup extracted from `main.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use tracing::info;

use acteon_server::auth::AuthProvider;
use acteon_server::auth::config::AuthFileConfig;
use acteon_server::auth::crypto::MasterKey;
use acteon_server::auth::watcher::AuthWatcher;
use acteon_server::config::ActeonConfig;
use acteon_state::StateStore;

use crate::require_decrypt;

/// Publish authentication after provider construction and gateway validation,
/// and optionally spawn the hot-reload watcher.
pub(crate) async fn init_auth_provider(
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
    prepared_auth: Option<(PathBuf, AuthFileConfig)>,
    store: &Arc<dyn StateStore>,
    execution_runtime: Option<&Arc<acteon_server::execution_authority::ExecutionAuthorityRuntime>>,
) -> Result<
    (
        Option<Arc<AuthProvider>>,
        Option<tokio::task::JoinHandle<()>>,
    ),
    Box<dyn std::error::Error>,
> {
    if !config.auth.enabled {
        return Ok((None, None));
    }
    let auth_master_key = master_key
        .ok_or("ACTEON_AUTH_KEY environment variable is required when auth is enabled")?
        .clone();

    let (auth_path, auth_config) =
        prepared_auth.ok_or("authentication configuration was not prepared")?;

    let provider = if let Some(authority_config) = &config.auth.authority {
        let fingerprint_key = acteon_server::auth::crypto::SecretString::new(
            std::env::var("ACTEON_AUTH_AUTHORITY_KEY")
                .map_err(|_| "ACTEON_AUTH_AUTHORITY_KEY is required for shared auth authority")?
                .into(),
        );
        let coordinator = if authority_config.bootstrap {
            acteon_governance::AuthorityCoordinator::initialize(
                Arc::clone(store),
                &authority_config.namespace,
                &authority_config.tenant,
                acteon_governance::CoordinatorLimits::default(),
            )
            .await?
        } else {
            acteon_governance::AuthorityCoordinator::connect(
                Arc::clone(store),
                &authority_config.namespace,
                &authority_config.tenant,
            )
            .await?
        };
        let authority = Arc::new(acteon_server::auth::authority::AuthAuthority::new(
            coordinator,
            authority_config,
            fingerprint_key,
        )?);
        if let Some(runtime) = execution_runtime {
            Arc::new(
                AuthProvider::new_with_scope_projection(
                    &auth_config,
                    Arc::clone(store),
                    authority,
                    runtime.projectors(),
                )
                .await?,
            )
        } else {
            Arc::new(
                AuthProvider::new_with_authority(&auth_config, Arc::clone(store), authority)
                    .await?,
            )
        }
    } else {
        Arc::new(AuthProvider::new(&auth_config, Arc::clone(store))?)
    };
    info!("auth provider initialized");

    // Spawn the auth watcher for hot-reload.
    let watcher_handle = if config.auth.watch.unwrap_or(true) {
        let watcher = AuthWatcher::new(Arc::clone(&provider), auth_path, auth_master_key);
        Some(watcher.spawn())
    } else {
        None
    };

    Ok((Some(provider), watcher_handle))
}

/// Build the action signature verifier from `[signing]` and the optional server signing key.
pub(crate) fn build_signature_verifier(
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
    server_signing_key: Option<&Arc<acteon_crypto::signing::ActionSigningKey>>,
) -> Result<Option<Arc<acteon_server::api::SignatureVerifier>>, Box<dyn std::error::Error>> {
    if !config.signing.enabled {
        return Ok(None);
    }
    let mut keyring = acteon_crypto::signing::Keyring::new();
    for entry in &config.signing.keyring {
        let raw_key = require_decrypt(&entry.public_key, master_key)?;
        let vk = if let Some(ref alg_str) = entry.algorithm {
            let alg = acteon_crypto::signing::SigningAlgorithm::parse(alg_str)?;
            acteon_crypto::signing::parse_verifying_key_with_algorithm(
                &raw_key,
                alg,
                &entry.signer_id,
                &entry.kid,
            )?
        } else {
            acteon_crypto::signing::parse_verifying_key_with_kid(
                &raw_key,
                &entry.signer_id,
                &entry.kid,
            )?
        };
        keyring.insert(vk);
    }
    // If a server signing key is configured, add its public key to the
    // keyring too so the server can verify its own server-originated
    // signatures.
    if let Some(sk) = server_signing_key {
        keyring.insert(sk.verifying_key());
    }
    let mut verifier =
        acteon_server::api::SignatureVerifier::new(keyring, config.signing.reject_unsigned);
    // Wire per-key (signer_id, kid) scope restrictions from config.
    for entry in &config.signing.keyring {
        verifier.add_scope(
            &entry.signer_id,
            &entry.kid,
            acteon_server::api::verify::SignerScope {
                tenants: entry.tenants.clone(),
                namespaces: entry.namespaces.clone(),
            },
        );
    }
    info!(
        keyring_size = verifier.keyring_len(),
        reject_unsigned = config.signing.reject_unsigned,
        reject_replay = config.signing.reject_replay,
        "action signing enabled"
    );
    Ok(Some(Arc::new(verifier)))
}
