use serde::Deserialize;

/// A named HMAC key for signing/verifying approval URLs (config representation).
#[derive(Debug, Deserialize)]
pub struct ApprovalKeyConfig {
    /// Key identifier (e.g. `"k1"`, `"k2"`).
    pub id: String,
    /// Hex-encoded HMAC secret.
    pub secret: String,
}

/// HTTP server bind configuration.
#[derive(Debug, Deserialize)]
pub struct ServerConfig {
    /// Address to bind to.
    #[serde(default = "default_host")]
    pub host: String,
    /// Explicit acknowledgement for unauthenticated non-loopback development binds.
    #[serde(default)]
    pub allow_unauthenticated_remote: bool,
    /// Port to listen on.
    #[serde(default = "default_port")]
    pub port: u16,
    /// Graceful shutdown timeout in seconds.
    ///
    /// One overall budget shared by HTTP/HTTPS connections, background work,
    /// pending audit records and telemetry flushing. SSE streams close when
    /// shutdown starts. Should exceed individual backend connection timeouts.
    #[serde(default = "default_shutdown_timeout")]
    pub shutdown_timeout_seconds: u64,
    /// External URL for building approval links (e.g. `https://acteon.example.com`).
    ///
    /// If not set, defaults to `http://localhost:{port}`.
    pub external_url: Option<String>,
    /// Hex-encoded HMAC secret for signing approval URLs.
    ///
    /// If not set, a random secret is generated on startup (approval URLs
    /// will not survive server restarts).
    pub approval_secret: Option<String>,
    /// Named HMAC keys for signing/verifying approval URLs (multi-key).
    ///
    /// The first key is the current signing key. Additional keys are accepted
    /// during verification to support key rotation.
    /// Takes precedence over `approval_secret` when set.
    pub approval_keys: Option<Vec<ApprovalKeyConfig>>,
    /// Maximum concurrent SSE connections per tenant (default: 10).
    ///
    /// Limits resource exhaustion from long-lived SSE connections. Each
    /// tenant is tracked independently.
    pub max_sse_connections_per_tenant: Option<usize>,
    /// Maximum number of concurrent dispatch operations (global limit).
    /// Defaults to 5,000.
    #[serde(default = "default_max_concurrent_dispatch")]
    pub max_concurrent_dispatch: usize,
    /// Allowed CORS origins.
    ///
    /// When empty (default), browsers may only use same-origin requests.
    /// Set to a list of specific origins to restrict cross-origin access,
    /// e.g. `["https://admin.example.com", "http://localhost:3000"]`.
    #[serde(default)]
    pub cors_allowed_origins: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            allow_unauthenticated_remote: false,
            port: default_port(),
            shutdown_timeout_seconds: default_shutdown_timeout(),
            external_url: None,
            approval_secret: None,
            approval_keys: None,
            max_sse_connections_per_tenant: None,
            max_concurrent_dispatch: default_max_concurrent_dispatch(),
            cors_allowed_origins: Vec::new(),
        }
    }
}

fn default_max_concurrent_dispatch() -> usize {
    5_000
}

fn default_shutdown_timeout() -> u64 {
    30
}

fn default_host() -> String {
    "127.0.0.1".to_owned()
}

fn default_port() -> u16 {
    8080
}

/// Admin UI configuration.
#[derive(Debug, Deserialize)]
pub struct UiConfig {
    /// Whether to serve the Admin UI.
    #[serde(default = "default_ui_enabled")]
    pub enabled: bool,
    /// Path to the directory containing the built Admin UI static files.
    /// Defaults to `"ui/dist"`.
    #[serde(default = "default_ui_dist")]
    pub dist_path: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            enabled: default_ui_enabled(),
            dist_path: default_ui_dist(),
        }
    }
}

fn default_ui_enabled() -> bool {
    true
}

fn default_ui_dist() -> String {
    "ui/dist".to_owned()
}

impl ServerConfig {
    /// Refuse an exposed unauthenticated listener unless explicitly acknowledged.
    pub fn validate_exposure(
        &self,
        host: &str,
        authenticated: bool,
        cli_acknowledged: bool,
    ) -> Result<(), String> {
        let loopback = host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        if !loopback && !authenticated && !self.allow_unauthenticated_remote && !cli_acknowledged {
            return Err("non-loopback binding requires authentication; for local development explicitly set server.allow_unauthenticated_remote=true or --allow-unauthenticated-remote".into());
        }
        for origin in &self.cors_allowed_origins {
            let url = reqwest::Url::parse(origin).map_err(|_| "invalid CORS origin")?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.path() != "/"
                || url.host_str().is_none()
            {
                return Err(
                    "CORS origins must be explicit HTTP(S) origins without credentials or paths"
                        .into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod exposure_tests {
    use super::*;
    #[test]
    fn remote_authentication_requires_explicit_acknowledgement() {
        let config = ServerConfig::default();
        for host in ["127.0.0.1", "::1"] {
            assert!(config.validate_exposure(host, false, false).is_ok());
        }
        for host in ["0.0.0.0", "::", "10.0.0.1", "localhost.evil.test"] {
            assert!(config.validate_exposure(host, false, false).is_err());
            assert!(config.validate_exposure(host, true, false).is_ok());
            assert!(config.validate_exposure(host, false, true).is_ok());
        }
    }
}
