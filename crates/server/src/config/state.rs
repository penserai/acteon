use serde::Deserialize;

/// Configuration for the state store backend.
#[derive(Debug, Deserialize)]
pub struct StateConfig {
    /// Which backend to use: `"memory"`, `"redis"`, `"postgres"`, or `"dynamodb"`.
    #[serde(default = "default_backend")]
    pub backend: String,

    /// Connection URL for the backend (e.g. `redis://localhost:6379`,
    /// `postgres://user:pass@localhost/acteon`).
    pub url: Option<String>,

    /// Key prefix for backends that support it. Defaults to `"acteon"`.
    pub prefix: Option<String>,

    /// AWS region for `DynamoDB` backend.
    pub region: Option<String>,

    /// `DynamoDB` table name.
    pub table_name: Option<String>,

    // ---- Postgres SSL fields ----
    /// SSL mode for `PostgreSQL` connections.
    #[serde(default)]
    pub ssl_mode: Option<String>,

    /// Path to the CA certificate for `PostgreSQL` SSL verification.
    #[serde(default)]
    pub ssl_root_cert: Option<String>,

    /// Path to the client certificate for `PostgreSQL` mTLS.
    #[serde(default)]
    pub ssl_cert: Option<String>,

    /// Path to the client private key for `PostgreSQL` mTLS.
    #[serde(default)]
    pub ssl_key: Option<String>,

    // ---- Redis TLS fields ----
    /// Whether to use TLS for Redis connections (uses `rediss://` scheme internally).
    #[serde(default)]
    pub tls_enabled: Option<bool>,

    /// Path to the CA certificate for Redis TLS verification.
    #[serde(default)]
    pub tls_ca_cert_path: Option<String>,

    /// Accept invalid certificates for Redis (dev/test only).
    #[serde(default)]
    pub tls_insecure: Option<bool>,

    /// How often (seconds) the `memory` backend sweeps TTL-expired entries
    /// and locks. The memory store evicts lazily on read, so entries that
    /// are never read again (one-shot dedup keys, settled counters, locks
    /// whose holder crashed) would otherwise accumulate. Defaults to 60s;
    /// set to `0` to disable the background sweeper. Ignored by other
    /// backends, which delegate expiry to the underlying store.
    #[serde(default = "default_memory_sweep_interval_secs")]
    pub memory_sweep_interval_secs: u64,

    /// Maximum state entries and lock names examined by one memory-backend
    /// sweep turn. A complete traversal resumes across intervals.
    #[serde(default = "default_memory_sweep_max_records")]
    pub memory_sweep_max_records: usize,
}

fn default_memory_sweep_interval_secs() -> u64 {
    60
}

fn default_memory_sweep_max_records() -> usize {
    1_000
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            backend: default_backend(),
            url: None,
            prefix: None,
            region: None,
            table_name: None,
            ssl_mode: None,
            ssl_root_cert: None,
            ssl_cert: None,
            ssl_key: None,
            tls_enabled: None,
            tls_ca_cert_path: None,
            tls_insecure: None,
            memory_sweep_interval_secs: default_memory_sweep_interval_secs(),
            memory_sweep_max_records: default_memory_sweep_max_records(),
        }
    }
}

fn default_backend() -> String {
    "memory".to_owned()
}
