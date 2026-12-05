use serde::Deserialize;

/// Top-level TLS configuration.
///
/// Controls both inbound HTTPS termination and outbound mTLS for backend
/// connections and provider HTTP calls.
///
/// # Example
///
/// ```toml
/// [tls]
/// enabled = true
///
/// [tls.server]
/// cert_path = "/etc/acteon/tls/server.crt"
/// key_path = "/etc/acteon/tls/server.key"
///
/// [tls.client]
/// ca_bundle_path = "/etc/acteon/tls/ca-bundle.crt"
/// ```
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// Whether TLS is enabled.
    #[serde(default)]
    pub enabled: bool,

    /// Server-side TLS for HTTPS termination.
    #[serde(default)]
    pub server: ServerTlsConfig,

    /// Client-side TLS for outbound connections.
    #[serde(default)]
    pub client: ClientTlsConfig,
}

/// Server-side TLS configuration for HTTPS termination.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerTlsConfig {
    /// Path to the server certificate PEM file.
    #[serde(default)]
    pub cert_path: Option<String>,

    /// Path to the server private key PEM file.
    #[serde(default)]
    pub key_path: Option<String>,

    /// Path to the CA certificate for client cert verification (enables inbound mTLS).
    #[serde(default)]
    pub client_ca_path: Option<String>,

    /// Minimum TLS version: `"1.2"` (default) or `"1.3"`.
    #[serde(default = "default_min_version")]
    pub min_version: String,

    /// Post-quantum hybrid key exchange policy (`X25519MLKEM768`, NIST FIPS 203):
    /// `"hybrid_preferred"` (default), `"hybrid_required"`, or `"classical"`.
    #[serde(default = "default_post_quantum")]
    pub post_quantum: String,
}

impl Default for ServerTlsConfig {
    fn default() -> Self {
        Self {
            cert_path: None,
            key_path: None,
            client_ca_path: None,
            min_version: default_min_version(),
            post_quantum: default_post_quantum(),
        }
    }
}

/// Client-side TLS configuration for outbound mTLS.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientTlsConfig {
    /// Path to the client certificate PEM file.
    #[serde(default)]
    pub cert_path: Option<String>,

    /// Path to the client private key PEM file.
    #[serde(default)]
    pub key_path: Option<String>,

    /// Path to a custom CA bundle PEM file. If omitted, Mozilla roots are used.
    #[serde(default)]
    pub ca_bundle_path: Option<String>,

    /// Accept invalid certificates (dev/test only).
    #[serde(default)]
    pub danger_accept_invalid_certs: bool,

    /// Minimum TLS version for outbound connections: `"1.2"` (default) or `"1.3"`.
    #[serde(default = "default_min_version")]
    pub min_version: String,

    /// Post-quantum hybrid key exchange policy for outbound TLS (`X25519MLKEM768`):
    /// `"hybrid_preferred"` (default), `"hybrid_required"`, or `"classical"`.
    #[serde(default = "default_post_quantum")]
    pub post_quantum: String,
}

impl Default for ClientTlsConfig {
    fn default() -> Self {
        Self {
            cert_path: None,
            key_path: None,
            ca_bundle_path: None,
            danger_accept_invalid_certs: false,
            min_version: default_min_version(),
            post_quantum: default_post_quantum(),
        }
    }
}

fn default_min_version() -> String {
    "1.2".to_owned()
}

fn default_post_quantum() -> String {
    "hybrid_preferred".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_misplaced_server_keys_under_tls() {
        let toml = r#"
enabled = true
cert_path = "/etc/acteon/tls/server.crt"
key_path = "/etc/acteon/tls/server.key"
"#;
        let err = toml::from_str::<TlsConfig>(toml).unwrap_err();
        assert!(
            err.to_string().contains("unknown field"),
            "expected unknown field error, got: {err}"
        );
    }

    #[test]
    fn rejects_unknown_client_ca_path_field() {
        let toml = r#"
enabled = true
[client]
ca_path = "/etc/acteon/tls/ca.crt"
"#;
        let err = toml::from_str::<TlsConfig>(toml).unwrap_err();
        assert!(
            err.to_string().contains("unknown field"),
            "expected unknown field error, got: {err}"
        );
    }

    #[test]
    fn parses_valid_nested_tls_config() {
        let toml = r#"
enabled = true
[server]
cert_path = "/etc/acteon/tls/server.crt"
key_path = "/etc/acteon/tls/server.key"
client_ca_path = "/etc/acteon/tls/client-ca.crt"
min_version = "1.3"
post_quantum = "hybrid_required"

[client]
ca_bundle_path = "/etc/acteon/tls/ca-bundle.crt"
min_version = "1.3"
post_quantum = "hybrid_preferred"
"#;
        let cfg: TlsConfig = toml::from_str(toml).unwrap();
        assert!(cfg.enabled);
        assert_eq!(
            cfg.server.cert_path.as_deref(),
            Some("/etc/acteon/tls/server.crt")
        );
        assert_eq!(cfg.server.min_version, "1.3");
        assert_eq!(cfg.server.post_quantum, "hybrid_required");
        assert_eq!(
            cfg.client.ca_bundle_path.as_deref(),
            Some("/etc/acteon/tls/ca-bundle.crt")
        );
    }
}
