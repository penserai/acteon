use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use acteon_state::{DistributedLock, KeyKind, StateKey, StateStore};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

/// Maximum time (ms) a probe can be in flight before it is considered stale.
/// If a probe request crashes or times out without calling `record_success`
/// or `record_failure`, the probe slot is freed after this interval.
const PROBE_TIMEOUT_MS: i64 = 30_000;

/// TTL for the short-lived distributed mutation lock.
const MUTATION_LOCK_TTL: Duration = Duration::from_secs(5);

/// State of a circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    /// Normal operation — requests flow through.
    Closed,
    /// Provider is failing — requests are rejected immediately.
    Open,
    /// Recovery probe — limited requests are allowed to test provider health.
    HalfOpen,
}

impl std::fmt::Display for CircuitState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => write!(f, "closed"),
            Self::Open => write!(f, "open"),
            Self::HalfOpen => write!(f, "half_open"),
        }
    }
}

/// Configuration for a per-provider circuit breaker.
#[derive(Debug, Clone)]
pub struct CircuitBreakerConfig {
    /// Number of consecutive failures before opening the circuit.
    pub failure_threshold: u32,
    /// Number of consecutive successes in `HalfOpen` state to close the circuit.
    pub success_threshold: u32,
    /// How long to wait in `Open` state before transitioning to `HalfOpen`.
    pub recovery_timeout: Duration,
    /// Optional fallback provider to use when the circuit is open.
    pub fallback_provider: Option<String>,
}

impl CircuitBreakerConfig {
    /// Validate configuration values.
    ///
    /// Returns `Err` with a description if any value is invalid:
    /// - `failure_threshold` must be >= 1
    /// - `success_threshold` must be >= 1
    ///
    /// `recovery_timeout = 0` is intentionally allowed (useful for testing).
    pub fn validate(&self) -> Result<(), String> {
        if self.failure_threshold < 1 {
            return Err("failure_threshold must be >= 1".into());
        }
        if self.success_threshold < 1 {
            return Err("success_threshold must be >= 1".into());
        }
        Ok(())
    }
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            success_threshold: 2,
            recovery_timeout: Duration::from_secs(60),
            fallback_provider: None,
        }
    }
}

/// Internal mutable state for a single circuit breaker.
///
/// Stored as JSON in the [`StateStore`] so that multiple gateway instances
/// share the same view of provider health.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CircuitData {
    state: CircuitState,
    consecutive_failures: u32,
    consecutive_successes: u32,
    /// Wall-clock time of last failure (ms since Unix epoch).
    #[serde(default)]
    last_failure_time_ms: Option<i64>,
    /// Wall-clock time when the current probe was started (ms since Unix epoch).
    /// Used for thundering-herd prevention: only one probe at a time in `HalfOpen`.
    /// Probes older than [`PROBE_TIMEOUT_MS`] are considered stale.
    #[serde(default)]
    probe_started_at_ms: Option<i64>,
}

impl Default for CircuitData {
    fn default() -> Self {
        Self {
            state: CircuitState::Closed,
            consecutive_failures: 0,
            consecutive_successes: 0,
            last_failure_time_ms: None,
            probe_started_at_ms: None,
        }
    }
}

/// Circuit breaker for a single provider.
///
/// State is persisted in a [`StateStore`] so that multiple gateway instances
/// share circuit state. A [`DistributedLock`] serialises mutations to prevent
/// lost updates.
///
/// Tracks provider health and automatically transitions between states:
/// - `Closed` (normal) -> `Open` (failing) when consecutive failures reach the threshold
/// - `Open` -> `HalfOpen` (probing) after the recovery timeout elapses
/// - `HalfOpen` -> `Closed` after consecutive successes reach the threshold
/// - `HalfOpen` -> `Open` on any failure
pub struct CircuitBreaker {
    clock: Arc<dyn acteon_time::Clock>,
    provider: String,
    config: CircuitBreakerConfig,
    store: Arc<dyn StateStore>,
    lock: Arc<dyn DistributedLock>,
}

impl CircuitBreaker {
    /// Create a new circuit breaker for the given provider.
    fn new(
        provider: impl Into<String>,
        config: CircuitBreakerConfig,
        store: Arc<dyn StateStore>,
        lock: Arc<dyn DistributedLock>,
    ) -> Self {
        Self {
            clock: Arc::new(acteon_time::SystemClock::default()),
            provider: provider.into(),
            config,
            store,
            lock,
        }
    }

    /// Build the [`StateKey`] used to persist this breaker's data.
    fn state_key(&self) -> StateKey {
        StateKey::new(
            "_system",
            "_global",
            KeyKind::Custom("circuit_breaker".into()),
            &self.provider,
        )
    }

    /// Build the distributed lock name for mutation serialisation.
    fn lock_name(&self) -> String {
        format!("cb:{}", self.provider)
    }

    /// Load state from the store.  Returns `CircuitData::default()` (Closed)
    /// if the key does not exist or on any error (fail-open).
    async fn load_state(&self) -> CircuitData {
        match self.store.get(&self.state_key()).await {
            Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
            Ok(None) => CircuitData::default(),
            Err(e) => {
                warn!(
                    provider = %self.provider,
                    error = %e,
                    "failed to load circuit breaker state, using default"
                );
                CircuitData::default()
            }
        }
    }

    /// Persist state to the store.  Errors are logged but not propagated
    /// (fail-open).
    async fn save_state(&self, data: &CircuitData) {
        let json = match serde_json::to_string(data) {
            Ok(j) => j,
            Err(e) => {
                warn!(
                    provider = %self.provider,
                    error = %e,
                    "failed to serialise circuit breaker state"
                );
                return;
            }
        };
        if let Err(e) = self.store.set(&self.state_key(), &json, None).await {
            warn!(
                provider = %self.provider,
                error = %e,
                "failed to save circuit breaker state"
            );
        }
    }

    /// Try to acquire the short-lived mutation lock.
    async fn acquire_mutation_lock(&self) -> Option<Box<dyn acteon_state::LockGuard>> {
        match self
            .lock
            .try_acquire(&self.lock_name(), MUTATION_LOCK_TTL)
            .await
        {
            Ok(guard) => guard,
            Err(e) => {
                warn!(
                    provider = %self.provider,
                    error = %e,
                    "failed to acquire circuit breaker mutation lock"
                );
                None
            }
        }
    }

    fn now_ms(&self) -> i64 {
        self.clock.now().timestamp_millis()
    }

    /// Check whether a probe is currently active (not stale).
    fn is_probe_active(&self, data: &CircuitData) -> bool {
        data.probe_started_at_ms
            .is_some_and(|t| (self.now_ms() - t) < PROBE_TIMEOUT_MS)
    }

    /// Acquire permission to send a request through this circuit breaker.
    ///
    /// This may trigger a transition from `Open` to `HalfOpen` if the
    /// recovery timeout has elapsed. In `HalfOpen` state, only one probe
    /// request is allowed at a time to prevent the thundering herd problem.
    ///
    /// **Side-effects:** In `HalfOpen` state, records `probe_started_at_ms`
    /// to reserve the probe slot. The caller **must** follow up with
    /// [`record_success`](Self::record_success) or
    /// [`record_failure`](Self::record_failure) to release the slot.
    ///
    /// Returns `(effective_state, Option<(from, to)>)` where the second
    /// element is `Some` when a state transition occurred.
    pub async fn try_acquire_permit(&self) -> (CircuitState, Option<(CircuitState, CircuitState)>) {
        let Some(guard) = self.acquire_mutation_lock().await else {
            // Cannot acquire lock — read state without mutation.
            let data = self.load_state().await;
            // If HalfOpen without lock, reject to be safe.
            if data.state == CircuitState::HalfOpen {
                return (CircuitState::Open, None);
            }
            return (data.state, None);
        };

        let mut data = self.load_state().await;
        let result;

        match data.state {
            CircuitState::Open => {
                let now = self.now_ms();
                let elapsed_ms = data
                    .last_failure_time_ms
                    .map_or(i64::MAX, |t| (now - t).max(0));
                #[allow(clippy::cast_possible_truncation)]
                let timeout_ms = self.config.recovery_timeout.as_millis() as i64;

                if elapsed_ms >= timeout_ms {
                    debug!(
                        provider = %self.provider,
                        "circuit breaker transitioning from open to half-open"
                    );
                    data.state = CircuitState::HalfOpen;
                    data.consecutive_successes = 0;
                    data.probe_started_at_ms = Some(now);
                    self.save_state(&data).await;
                    result = (
                        CircuitState::HalfOpen,
                        Some((CircuitState::Open, CircuitState::HalfOpen)),
                    );
                } else {
                    result = (CircuitState::Open, None);
                }
            }
            CircuitState::HalfOpen => {
                if self.is_probe_active(&data) {
                    // Probe in flight — reject.
                    result = (CircuitState::Open, None);
                } else {
                    // No active probe — allow this request as the new probe.
                    data.probe_started_at_ms = Some(self.now_ms());
                    self.save_state(&data).await;
                    result = (CircuitState::HalfOpen, None);
                }
            }
            CircuitState::Closed => {
                result = (CircuitState::Closed, None);
            }
        }

        let _ = guard.release().await;
        result
    }

    /// Record a successful execution.
    ///
    /// Returns `Some((from, to))` if a state transition occurred.
    pub async fn record_success(&self) -> Option<(CircuitState, CircuitState)> {
        let guard = self.acquire_mutation_lock().await?;

        let mut data = self.load_state().await;
        let transition;

        match data.state {
            CircuitState::HalfOpen => {
                data.consecutive_successes += 1;
                data.probe_started_at_ms = None;
                if data.consecutive_successes >= self.config.success_threshold {
                    info!(
                        provider = %self.provider,
                        successes = data.consecutive_successes,
                        "circuit breaker closing after successful probes"
                    );
                    data.state = CircuitState::Closed;
                    data.consecutive_failures = 0;
                    data.consecutive_successes = 0;
                    transition = Some((CircuitState::HalfOpen, CircuitState::Closed));
                } else {
                    transition = None;
                }
                self.save_state(&data).await;
            }
            CircuitState::Closed => {
                if data.consecutive_failures > 0 {
                    data.consecutive_failures = 0;
                    self.save_state(&data).await;
                }
                transition = None;
            }
            CircuitState::Open => {
                transition = None;
            }
        }

        let _ = guard.release().await;
        transition
    }

    /// Record a failed execution.
    ///
    /// Returns `Some((from, to))` if a state transition occurred.
    pub async fn record_failure(&self) -> Option<(CircuitState, CircuitState)> {
        let guard = self.acquire_mutation_lock().await?;

        let mut data = self.load_state().await;
        let now = self.now_ms();
        let transition;

        match data.state {
            CircuitState::Closed => {
                data.consecutive_failures += 1;
                data.last_failure_time_ms = Some(now);
                if data.consecutive_failures >= self.config.failure_threshold {
                    info!(
                        provider = %self.provider,
                        failures = data.consecutive_failures,
                        threshold = self.config.failure_threshold,
                        "circuit breaker opening"
                    );
                    data.state = CircuitState::Open;
                    transition = Some((CircuitState::Closed, CircuitState::Open));
                } else {
                    transition = None;
                }
                self.save_state(&data).await;
            }
            CircuitState::HalfOpen => {
                info!(
                    provider = %self.provider,
                    "circuit breaker re-opening after half-open probe failure"
                );
                data.state = CircuitState::Open;
                data.last_failure_time_ms = Some(now);
                data.consecutive_successes = 0;
                data.probe_started_at_ms = None;
                transition = Some((CircuitState::HalfOpen, CircuitState::Open));
                self.save_state(&data).await;
            }
            CircuitState::Open => {
                data.last_failure_time_ms = Some(now);
                transition = None;
                self.save_state(&data).await;
            }
        }

        let _ = guard.release().await;
        transition
    }

    /// Get current state without triggering transitions.
    pub async fn state(&self) -> CircuitState {
        self.load_state().await.state
    }

    /// Get the configuration for this circuit breaker.
    pub fn config(&self) -> &CircuitBreakerConfig {
        &self.config
    }

    /// Get the provider name.
    pub fn provider_name(&self) -> &str {
        &self.provider
    }

    /// Force the circuit breaker to `Open` state (manual trip).
    ///
    /// This is intended for operator intervention during incidents.
    /// The `last_failure_time_ms` is set to the current time so the normal
    /// recovery timeout applies from this point forward.
    pub async fn trip(&self) {
        if let Some(guard) = self.acquire_mutation_lock().await {
            let data = CircuitData {
                state: CircuitState::Open,
                consecutive_failures: self.config.failure_threshold,
                consecutive_successes: 0,
                last_failure_time_ms: Some(self.now_ms()),
                probe_started_at_ms: None,
            };
            self.save_state(&data).await;
            let _ = guard.release().await;
        }
    }

    /// Reset the circuit breaker to `Closed` state.
    pub async fn reset(&self) {
        if let Some(guard) = self.acquire_mutation_lock().await {
            self.save_state(&CircuitData::default()).await;
            let _ = guard.release().await;
        }
    }
}

impl std::fmt::Debug for CircuitBreaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CircuitBreaker")
            .field("provider", &self.provider)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Registry managing circuit breakers for multiple providers.
///
/// Built once at gateway construction time and then used immutably for
/// circuit state lookups. Individual [`CircuitBreaker`] instances handle
/// their own internal mutability through the shared [`StateStore`] and
/// [`DistributedLock`].
pub struct CircuitBreakerRegistry {
    clock: Arc<dyn acteon_time::Clock>,
    breakers: HashMap<String, CircuitBreaker>,
    store: Arc<dyn StateStore>,
    lock: Arc<dyn DistributedLock>,
}

impl CircuitBreakerRegistry {
    /// Create an empty registry backed by the given state store and lock.
    pub fn new(store: Arc<dyn StateStore>, lock: Arc<dyn DistributedLock>) -> Self {
        Self {
            clock: Arc::new(acteon_time::SystemClock::default()),
            breakers: HashMap::new(),
            store,
            lock,
        }
    }

    /// Use a shared clock for recovery and probe expiration.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn acteon_time::Clock>) -> Self {
        for breaker in self.breakers.values_mut() {
            breaker.clock = Arc::clone(&clock);
        }
        self.clock = clock;
        self
    }

    /// Register a circuit breaker for a provider.
    pub fn register(&mut self, provider: impl Into<String>, config: CircuitBreakerConfig) {
        let name = provider.into();
        let mut breaker = CircuitBreaker::new(
            name,
            config,
            Arc::clone(&self.store),
            Arc::clone(&self.lock),
        );
        breaker.clock = Arc::clone(&self.clock);
        self.breakers.insert(breaker.provider.clone(), breaker);
    }

    /// Look up the circuit breaker for a provider.
    pub fn get(&self, provider: &str) -> Option<&CircuitBreaker> {
        self.breakers.get(provider)
    }

    /// Return a sorted list of all provider names that have circuit breakers.
    pub fn providers(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.breakers.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// Return the number of registered circuit breakers.
    pub fn len(&self) -> usize {
        self.breakers.len()
    }

    /// Return `true` if no circuit breakers are registered.
    pub fn is_empty(&self) -> bool {
        self.breakers.is_empty()
    }
}

impl std::fmt::Debug for CircuitBreakerRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CircuitBreakerRegistry")
            .field("providers", &self.providers())
            .finish()
    }
}

#[cfg(test)]
mod tests;
