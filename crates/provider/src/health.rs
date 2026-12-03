use crate::registry::ProviderRegistry;
use futures::{StreamExt, stream};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

/// Samples are reused for at most ten seconds after a probe batch starts.
pub const HEALTH_CACHE_TTL: Duration = Duration::from_secs(10);
/// One deadline for the entire batch, including queued providers.
const HEALTH_CHECK_DEADLINE: Duration = Duration::from_secs(2);
const HEALTH_CHECK_CONCURRENCY: usize = 8;

pub(crate) struct HealthSnapshot {
    started: Instant,
    statuses: Vec<HealthStatus>,
}

/// The health status of a single provider.
#[derive(Debug, Clone)]
pub struct HealthStatus {
    /// The provider name.
    pub provider: String,
    /// Whether the provider is healthy.
    pub healthy: bool,
    /// An error message if the provider is unhealthy.
    pub error: Option<String>,
    /// Unix timestamp in milliseconds when this check completed or timed out.
    pub checked_at_ms: i64,
}

/// Return a cached health sample, refreshing at most once per ten seconds.
///
/// Concurrent callers share one refresh. At most eight providers are checked
/// concurrently under a two-second batch deadline. Hung checks are cancelled,
/// and providers that could not be checked before the deadline are unhealthy
/// with an explicit timeout error. No probe tasks outlive the caller.
pub async fn check_all(registry: &ProviderRegistry) -> Vec<HealthStatus> {
    let mut cache = registry.health_cache.lock().await;
    if let Some(snapshot) = cache.as_ref()
        && snapshot.started.elapsed() < HEALTH_CACHE_TTL
    {
        return snapshot.statuses.clone();
    }
    let started = Instant::now();
    let deadline = started + HEALTH_CHECK_DEADLINE;
    let providers: Vec<_> = registry
        .list()
        .into_iter()
        .filter_map(|name| registry.get(name).map(|p| (name.to_owned(), p)))
        .collect();

    let probes: Vec<_> = providers.into_iter()
        .map(|(name, provider): (String, std::sync::Arc<dyn crate::provider::DynProvider>)| async move {
            let error = if Instant::now() >= deadline {
                Some("health check not started before batch deadline".into())
            } else {
                match tokio::time::timeout_at(deadline, provider.health_check()).await {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some("health check exceeded two-second batch deadline".into()),
                }
            };
            HealthStatus {
                provider: name,
                healthy: error.is_none(),
                error,
                checked_at_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |elapsed| {
                        i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
                    }),
            }
        }).collect();
    let mut results: Vec<_> = stream::iter(probes)
        .buffer_unordered(HEALTH_CHECK_CONCURRENCY)
        .collect()
        .await;
    results.sort_unstable_by(|a, b| a.provider.cmp(&b.provider));
    *cache = Some(HealthSnapshot {
        started,
        statuses: results.clone(),
    });
    results
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use acteon_core::{Action, ProviderResponse};

    use super::*;
    use crate::error::ProviderError;
    use crate::provider::Provider;

    #[derive(Default)]
    struct ProbeCounts {
        calls: AtomicUsize,
        active: AtomicUsize,
        peak: AtomicUsize,
    }

    struct ActiveProbe(Arc<ProbeCounts>);
    impl Drop for ActiveProbe {
        fn drop(&mut self) {
            self.0.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Probe {
        name: String,
        counts: Arc<ProbeCounts>,
        latency: Option<Duration>,
    }

    impl Provider for Probe {
        fn name(&self) -> &str {
            &self.name
        }
        async fn execute(&self, _: &Action) -> Result<ProviderResponse, ProviderError> {
            unreachable!("health checks must not dispatch actions")
        }
        async fn health_check(&self) -> Result<(), ProviderError> {
            self.counts.calls.fetch_add(1, Ordering::SeqCst);
            let active = self.counts.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.counts.peak.fetch_max(active, Ordering::SeqCst);
            let _guard = ActiveProbe(self.counts.clone());
            if let Some(latency) = self.latency {
                tokio::time::sleep(latency).await;
            } else {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    }

    fn probes(count: usize, latency: Option<Duration>) -> (ProviderRegistry, Arc<ProbeCounts>) {
        let mut registry = ProviderRegistry::new();
        let counts = Arc::new(ProbeCounts::default());
        for index in 0..count {
            registry.register(Arc::new(Probe {
                name: format!("probe-{index:03}"),
                counts: counts.clone(),
                latency,
            }));
        }
        (registry, counts)
    }

    #[tokio::test(start_paused = true)]
    async fn hung_probes_share_one_deadline_and_refresh_across_readers() {
        let (registry, counts) = probes(24, None);
        let started = Instant::now();
        let responses = futures::future::join_all((0..16).map(|_| check_all(&registry))).await;
        assert_eq!(started.elapsed(), HEALTH_CHECK_DEADLINE);
        assert_eq!(
            counts.calls.load(Ordering::SeqCst),
            HEALTH_CHECK_CONCURRENCY
        );
        assert_eq!(counts.peak.load(Ordering::SeqCst), HEALTH_CHECK_CONCURRENCY);
        assert_eq!(
            counts.active.load(Ordering::SeqCst),
            0,
            "timed-out probes must be dropped"
        );
        for response in &responses {
            assert_eq!(response.len(), 24);
            assert!(
                response.iter().all(|status| !status.healthy
                    && status.error.as_deref().unwrap().contains("deadline"))
            );
            assert_eq!(response[0].checked_at_ms, responses[0][0].checked_at_ms);
        }
        tokio::time::advance(HEALTH_CACHE_TTL).await;
        check_all(&registry).await;
        assert_eq!(
            counts.calls.load(Ordering::SeqCst),
            HEALTH_CHECK_CONCURRENCY * 2
        );
    }

    #[tokio::test(start_paused = true)]
    async fn slow_probes_run_concurrently_and_registry_changes_invalidate_samples() {
        let (mut registry, counts) = probes(24, Some(Duration::from_millis(100)));
        let started = Instant::now();
        assert!(
            check_all(&registry)
                .await
                .iter()
                .all(|status| status.healthy)
        );
        assert_eq!(started.elapsed(), Duration::from_millis(300));
        assert_eq!(counts.peak.load(Ordering::SeqCst), HEALTH_CHECK_CONCURRENCY);
        check_all(&registry).await;
        assert_eq!(counts.calls.load(Ordering::SeqCst), 24);
        registry.register(Arc::new(UnhealthyProvider));
        let statuses = check_all(&registry).await;
        assert_eq!(statuses.len(), 25);
        assert_eq!(counts.calls.load(Ordering::SeqCst), 48);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_refresh_releases_probes_and_cache_lock() {
        let (registry, counts) = probes(8, None);
        let registry = Arc::new(registry);
        let caller = registry.clone();
        let task = tokio::spawn(async move { check_all(&caller).await });
        tokio::task::yield_now().await;
        assert_eq!(counts.active.load(Ordering::SeqCst), 8);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(counts.active.load(Ordering::SeqCst), 0);
        assert_eq!(check_all(&registry).await.len(), 8);
    }

    struct HealthyProvider;

    impl Provider for HealthyProvider {
        fn name(&self) -> &str {
            "healthy"
        }

        async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
            Ok(ProviderResponse::success(serde_json::Value::Null))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct UnhealthyProvider;

    impl Provider for UnhealthyProvider {
        fn name(&self) -> &str {
            "unhealthy"
        }

        async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
            Err(ProviderError::ExecutionFailed("always fails".into()))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Err(ProviderError::Connection("connection refused".into()))
        }
    }

    #[tokio::test]
    async fn check_all_empty_registry() {
        let reg = ProviderRegistry::new();
        let statuses = check_all(&reg).await;
        assert!(statuses.is_empty());
    }

    #[tokio::test]
    async fn check_all_mixed() {
        let mut reg = ProviderRegistry::new();
        reg.register(Arc::new(HealthyProvider));
        reg.register(Arc::new(UnhealthyProvider));

        let statuses = check_all(&reg).await;
        assert_eq!(statuses.len(), 2);

        let healthy = statuses.iter().find(|s| s.provider == "healthy").unwrap();
        assert!(healthy.healthy);
        assert!(healthy.error.is_none());

        let unhealthy = statuses.iter().find(|s| s.provider == "unhealthy").unwrap();
        assert!(!unhealthy.healthy);
        assert!(
            unhealthy
                .error
                .as_deref()
                .unwrap()
                .contains("connection refused")
        );
    }

    #[tokio::test]
    async fn check_all_all_healthy() {
        let mut reg = ProviderRegistry::new();
        reg.register(Arc::new(HealthyProvider));

        let statuses = check_all(&reg).await;
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].healthy);
    }
}
