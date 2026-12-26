//! Acteon HTTP Client
//!
//! A native Rust client for interacting with the Acteon action gateway via its REST API.
//!
//! # Quick Start
//!
//! ```no_run
//! use acteon_client::{ActeonClient, ActeonClientBuilder};
//! use acteon_core::ActionRequest;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), acteon_client::Error> {
//!     // Create a client
//!     let client = ActeonClient::new("http://localhost:8080");
//!
//!     // Check health
//!     if client.health().await? {
//!         println!("Server is healthy");
//!     }
//!
//!     // Dispatch an action
//!     let action = ActionRequest::new(
//!         "email",
//!         "send_notification",
//!         serde_json::json!({"to": "user@example.com", "subject": "Hello"}),
//!     );
//!
//!     let outcome = client.dispatch(&action).await?;
//!     println!("Outcome: {:?}", outcome);
//!
//!     Ok(())
//! }
//! ```
//!
//! # Features
//!
//! - Single and batch action dispatch
//! - Rule management (list, reload, enable/disable)
//! - Audit trail queries
//! - Configurable timeouts and retry policies
//! - Builder pattern for advanced configuration
//!
//! # Configuration
//!
//! Use the builder pattern for custom configuration:
//!
//! ```no_run
//! use acteon_client::ActeonClientBuilder;
//! use std::time::Duration;
//!
//! let client = ActeonClientBuilder::new("http://localhost:8080")
//!     .timeout(Duration::from_secs(30))
//!     .api_key("your-api-key")
//!     .build()
//!     .unwrap();
//! ```

pub mod a2a;
pub mod agent_services;
pub use agent_services::{
    AgentPeerAuthorizationReceipt, AgentPeerAuthorizationStatus, AgentPeerCancelReceipt,
    AgentPeerCancelStatus, AgentPeerContinuationReceipt, AgentPeerContinuationStatus,
    AgentPeerSelectionOption, AgentPeerSendReceipt, AgentPeerSendStatus, AgentServiceA2aStream,
    AgentServiceListOptions, AgentServiceParent, AgentServiceProviderAbort,
    AgentServicePushAuthentication, AgentServicePushConfig, AgentServicePushConfigInput,
    AgentServicePushConfigPage, AgentServiceReceipt, AgentServiceStopReceipt, AgentServiceTaskPage,
};
pub mod aws;
pub mod azure;
mod error;
mod platform;
mod platform_catalog;
pub use platform_catalog::PlatformOperation;
pub mod gcp;
pub mod workforce;
pub use workforce::*;
pub mod governance;
pub use governance::*;
pub mod stream;
pub mod webhook;

// Domain-specific modules containing `impl ActeonClient` blocks and model types.
mod identity;
pub use acteon_core::{CredentialIdentity, PrincipalIdentity, PrincipalKind};
mod analytics;
mod approvals;
mod audit;
mod bus;
mod chains;
mod circuit_breakers;
mod compliance;
mod coverage;
mod dispatch;
mod dlq;
mod dlq_recovery;
mod events;
mod executions;
mod groups;
mod metrics;
mod plugins;
mod providers;
mod queues;
mod quotas;
mod recurring;
mod retention;
mod rules;
mod signing_keys;
mod silences;
mod streaming;
mod swarm;
mod templates;
mod time_intervals;
mod workflows;

pub use error::Error;
pub use stream::{EventStream, StreamFilter, StreamItem};

// Re-export core attachment type so callers don't need a direct `acteon_core` dependency.
pub use acteon_core::Attachment;

// Re-export all public types from domain modules so the public API is unchanged.
pub use analytics::*;
pub use approvals::*;
pub use audit::*;
pub use bus::*;
pub use chains::*;
pub use compliance::*;
pub use coverage::*;
pub use dispatch::*;
pub use dlq::*;
pub use dlq_recovery::*;
pub use events::*;
pub use executions::*;
pub use groups::*;
pub use plugins::*;
pub use queues::*;
pub use quotas::*;
pub use recurring::*;
pub use retention::*;
pub use rules::*;
pub use signing_keys::*;
pub use silences::*;
pub use swarm::*;
pub use templates::*;
pub use time_intervals::*;
pub use workflows::*;

use std::time::Duration;

use reqwest::Client;

pub use acteon_crypto::tls::{MinTlsVersion, PostQuantumTlsMode};

/// Default request timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// RFC 3986 unreserved characters are left literal; every other character
/// (including `/`, `\`, `?`, `#`, `%`, spaces, and control characters) is
/// percent-encoded so a caller-supplied identifier cannot traverse or inject
/// path/query components.
const PATH_SEGMENT_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Validate and percent-encode a single HTTP path segment.
///
/// Rejects empty strings and dot-segments (`.` and `..`) to prevent path
/// traversal or unintended route resolution.
pub(crate) fn encode_path_segment(value: &str) -> Result<String, Error> {
    if matches!(value, "" | "." | "..") {
        return Err(Error::Configuration(format!(
            "invalid path segment: {value:?}"
        )));
    }
    Ok(percent_encoding::utf8_percent_encode(value, PATH_SEGMENT_SET).to_string())
}

/// HTTP client for the Acteon action gateway.
///
/// Provides methods for dispatching actions, managing rules, and querying audit logs
/// via the REST API.
#[derive(Clone)]
pub struct ActeonClient {
    pub(crate) client: Client,
    pub(crate) stream_client: Client,
    pub(crate) base_url: String,
    pub(crate) api_key: Option<String>,
}

impl std::fmt::Debug for ActeonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActeonClient")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

/// Builder for configuring an [`ActeonClient`].
pub struct ActeonClientBuilder {
    base_url: String,
    timeout: Duration,
    api_key: Option<String>,
    client: Option<Client>,
    stream_client: Option<Client>,
    ca_cert_path: Option<String>,
    client_cert_path: Option<String>,
    client_key_path: Option<String>,
    danger_accept_invalid_certs: bool,
    min_tls_version: MinTlsVersion,
    post_quantum_tls: PostQuantumTlsMode,
}

impl std::fmt::Debug for ActeonClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActeonClientBuilder")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("has_custom_client", &self.client.is_some())
            .field("has_custom_stream_client", &self.stream_client.is_some())
            .field("has_ca_cert", &self.ca_cert_path.is_some())
            .field("has_client_cert", &self.client_cert_path.is_some())
            .field("has_client_key", &self.client_key_path.is_some())
            .field(
                "danger_accept_invalid_certs",
                &self.danger_accept_invalid_certs,
            )
            .field("min_tls_version", &self.min_tls_version)
            .field("post_quantum_tls", &self.post_quantum_tls)
            .finish()
    }
}

impl ActeonClientBuilder {
    /// Create a new builder with the given base URL.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            timeout: DEFAULT_TIMEOUT,
            api_key: None,
            client: None,
            stream_client: None,
            ca_cert_path: None,
            client_cert_path: None,
            client_key_path: None,
            danger_accept_invalid_certs: false,
            min_tls_version: MinTlsVersion::default(),
            post_quantum_tls: PostQuantumTlsMode::default(),
        }
    }

    /// Set the request timeout.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the API key for authentication.
    #[must_use]
    pub fn api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// Set a custom CA certificate file (PEM) for server verification.
    ///
    /// When set, only certificates signed by this CA will be trusted.
    /// If not set, the system's default root certificates are used.
    #[must_use]
    pub fn ca_cert_path(mut self, path: impl Into<String>) -> Self {
        self.ca_cert_path = Some(path.into());
        self
    }

    /// Set client certificate and key files (PEM) for mTLS.
    ///
    /// Both paths must be provided for client certificate authentication.
    #[must_use]
    pub fn client_cert(
        mut self,
        cert_path: impl Into<String>,
        key_path: impl Into<String>,
    ) -> Self {
        self.client_cert_path = Some(cert_path.into());
        self.client_key_path = Some(key_path.into());
        self
    }

    /// Skip certificate verification (dev/test only).
    ///
    /// # Warning
    ///
    /// This completely disables TLS certificate validation. Only use in
    /// development or testing environments.
    #[must_use]
    pub fn danger_accept_invalid_certs(mut self, accept: bool) -> Self {
        self.danger_accept_invalid_certs = accept;
        self
    }

    /// Set the minimum TLS protocol version (`1.2` or `1.3`).
    ///
    /// Defaults to [`MinTlsVersion::Tls12`]. When [`PostQuantumTlsMode::HybridRequired`]
    /// is configured, TLS 1.3 is always enforced.
    #[must_use]
    pub fn min_tls_version(mut self, min_version: MinTlsVersion) -> Self {
        self.min_tls_version = min_version;
        self
    }

    /// Set the post-quantum hybrid key exchange policy (`X25519MLKEM768`, NIST FIPS 203).
    ///
    /// Defaults to [`PostQuantumTlsMode::HybridPreferred`].
    #[must_use]
    pub fn post_quantum_tls(mut self, mode: PostQuantumTlsMode) -> Self {
        self.post_quantum_tls = mode;
        self
    }

    /// Use a custom reqwest Client.
    ///
    /// Useful for configuring TLS, proxies, or other advanced settings.
    #[must_use]
    pub fn client(mut self, client: Client) -> Self {
        self.client = Some(client);
        self
    }

    /// Use a custom reqwest client for long-lived streams.
    ///
    /// Configure this client without a total request timeout. Connection and
    /// read-idle timeouts may still be applied. Redirects and retries should
    /// remain disabled for governed agent streams.
    #[must_use]
    pub fn stream_client(mut self, client: Client) -> Self {
        self.stream_client = Some(client);
        self
    }

    /// Build the client.
    pub fn build(self) -> Result<ActeonClient, Error> {
        let needs_default_client = self.client.is_none() || self.stream_client.is_none();
        let loaded_tls = if needs_default_client {
            Some(
                acteon_crypto::tls::LoadedTlsClientConfig::load_with_policy(
                    self.client_cert_path.as_deref(),
                    self.client_key_path.as_deref(),
                    self.ca_cert_path.as_deref(),
                    self.danger_accept_invalid_certs,
                    self.min_tls_version,
                    self.post_quantum_tls,
                )
                .map_err(|e| Error::Configuration(e.to_string()))?,
            )
        } else {
            None
        };

        let build_client = |streaming: bool| -> Result<Client, Error> {
            let tls = loaded_tls
                .as_ref()
                .expect("loaded_tls initialized whenever a default client is built");
            let mut builder = tls
                .client_builder()
                .map_err(|e| Error::Configuration(e.to_string()))?
                .retry(reqwest::retry::never())
                .redirect(reqwest::redirect::Policy::none());
            builder = if streaming {
                builder.connect_timeout(self.timeout)
            } else {
                builder.timeout(self.timeout)
            };

            builder
                .build()
                .map_err(|e| Error::Configuration(e.to_string()))
        };
        let custom_client = self.client.is_some();
        let client = match self.client {
            Some(client) => client,
            None => build_client(false)?,
        };
        let stream_client = match self.stream_client {
            Some(client) => client,
            None if custom_client => client.clone(),
            None => build_client(true)?,
        };

        Ok(ActeonClient {
            client,
            stream_client,
            base_url: self.base_url,
            api_key: self.api_key,
        })
    }
}

impl ActeonClient {
    /// Create a new client with default configuration.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use acteon_client::ActeonClient;
    ///
    /// let client = ActeonClient::new("http://localhost:8080");
    /// ```
    pub fn new(base_url: impl Into<String>) -> Self {
        ActeonClientBuilder::new(base_url)
            .build()
            .expect("default client configuration should not fail")
    }

    /// Create a builder for advanced configuration.
    pub fn builder(base_url: impl Into<String>) -> ActeonClientBuilder {
        ActeonClientBuilder::new(base_url)
    }

    /// Get the base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Add authorization header if API key is set.
    pub(crate) fn add_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => req.header("Authorization", format!("Bearer {key}")),
            None => req,
        }
    }

    // =========================================================================
    // Health
    // =========================================================================

    /// Check if the server is healthy.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), acteon_client::Error> {
    /// use acteon_client::ActeonClient;
    ///
    /// let client = ActeonClient::new("http://localhost:8080");
    /// let healthy = client.health().await?;
    /// assert!(healthy);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn health(&self) -> Result<bool, Error> {
        let url = format!("{}/health", self.base_url);
        let response = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        Ok(response.status().is_success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_trims_trailing_slash() {
        let client = ActeonClient::new("http://localhost:8080/");
        assert_eq!(client.base_url(), "http://localhost:8080");
    }

    #[test]
    fn client_preserves_url_without_slash() {
        let client = ActeonClient::new("http://localhost:8080");
        assert_eq!(client.base_url(), "http://localhost:8080");
    }

    #[test]
    fn builder_sets_api_key() {
        let client = ActeonClientBuilder::new("http://localhost:8080")
            .api_key("test-key")
            .build()
            .unwrap();
        assert_eq!(client.api_key, Some("test-key".to_string()));
        assert!(!format!("{client:?}").contains("test-key"));
    }

    #[test]
    fn encode_path_segment_rejects_traversal_and_encodes_separators() {
        assert!(encode_path_segment("").is_err());
        assert!(encode_path_segment(".").is_err());
        assert!(encode_path_segment("..").is_err());
        assert_eq!(encode_path_segment("a/b?c#d").unwrap(), "a%2Fb%3Fc%23d");
        assert_eq!(encode_path_segment("chain-1_v2.0").unwrap(), "chain-1_v2.0");
    }

    #[test]
    fn batch_result_helpers() {
        use acteon_core::{ActionOutcome, ProviderResponse};

        let success = BatchResult::Success(ActionOutcome::Executed(ProviderResponse::success(
            serde_json::json!({}),
        )));
        assert!(success.is_success());
        assert!(!success.is_error());
        assert!(success.outcome().is_some());
        assert!(success.error().is_none());

        let error = BatchResult::Error {
            error: ErrorResponse {
                code: "ERR".to_string(),
                message: "test".to_string(),
                retryable: false,
            },
        };
        assert!(!error.is_success());
        assert!(error.is_error());
        assert!(error.outcome().is_none());
        assert!(error.error().is_some());
    }
}

#[cfg(feature = "stream-processing")]
pub mod stream_stage;
#[cfg(feature = "stream-processing")]
pub use stream_stage::{HttpStageSubscription, HttpStreamStageSource};

#[cfg(test)]
mod permit_tests;

pub mod timeline;

/// Credential-scoped HTTP dispatch request.
pub use acteon_core::ActionRequest;
