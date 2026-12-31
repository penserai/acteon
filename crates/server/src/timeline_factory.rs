//! Timeline lifecycle, independent from action audit.
use crate::{config::ActeonConfig, error::ServerError};
use acteon_timeline::{
    TimelineService, TimelineStore,
    config::TimelineConfig,
    ledger::{DiskLedger, LedgerArchiveSink},
};
use std::sync::Arc;

fn resolve_settings(config: &ActeonConfig) -> TimelineConfig {
    let mut settings = config.timeline.clone();
    if settings.backend == "audit" {
        settings.backend.clone_from(&config.audit.backend);
        if settings.url.is_none() {
            settings.url.clone_from(&config.audit.url);
        }
        if settings.ssl_mode.is_none() {
            settings.ssl_mode.clone_from(&config.audit.ssl_mode);
        }
        if settings.ssl_root_cert.is_none() {
            settings
                .ssl_root_cert
                .clone_from(&config.audit.ssl_root_cert);
        }
        if settings.ssl_cert.is_none() {
            settings.ssl_cert.clone_from(&config.audit.ssl_cert);
        }
        if settings.ssl_key.is_none() {
            settings.ssl_key.clone_from(&config.audit.ssl_key);
        }
    }
    settings
}

async fn build_store(
    settings: &TimelineConfig,
    client: reqwest::Client,
) -> Result<Arc<dyn TimelineStore>, ServerError> {
    let fail = |e: acteon_timeline::Error| ServerError::Config(e.to_string());
    match settings.backend.as_str() {
        "memory" if settings.allow_memory => Ok(Arc::new(
            acteon_timeline::memory::MemoryTimelineStore::default(),
        )),
        "elasticsearch" => Ok(Arc::new(
            acteon_timeline::elasticsearch::ElasticsearchTimelineStore::new(
                client,
                settings
                    .url
                    .as_deref()
                    .ok_or_else(|| ServerError::Config("timeline URL required".into()))?,
                &settings.collection,
            )
            .await
            .map_err(fail)?,
        )),
        "clickhouse" => Ok(Arc::new(
            acteon_timeline::clickhouse::ClickHouseTimelineStore::new(
                client,
                settings
                    .url
                    .as_deref()
                    .ok_or_else(|| ServerError::Config("timeline URL required".into()))?,
                &settings.collection,
            )
            .await
            .map_err(fail)?,
        )),
        "postgres" => {
            #[cfg(feature = "postgres")]
            {
                let url = settings
                    .url
                    .as_deref()
                    .ok_or_else(|| ServerError::Config("timeline URL required".into()))?;
                let mut pg = acteon_timeline::postgres::PostgresTimelineConfig::new(
                    url,
                    &settings.collection,
                );
                if let Some(max_connections) = settings.max_connections {
                    pg = pg.with_max_connections(max_connections);
                }
                if let Some(ref mode) = settings.ssl_mode {
                    pg = pg.with_ssl_mode(mode);
                }
                if let Some(ref root) = settings.ssl_root_cert {
                    pg = pg.with_ssl_root_cert(root);
                }
                if let Some(ref cert) = settings.ssl_cert {
                    pg = pg.with_ssl_cert(cert);
                }
                if let Some(ref key) = settings.ssl_key {
                    pg = pg.with_ssl_key(key);
                }
                Ok(Arc::new(
                    acteon_timeline::postgres::PostgresTimelineStore::new(&pg)
                        .await
                        .map_err(fail)?,
                ))
            }
            #[cfg(not(feature = "postgres"))]
            {
                Err(ServerError::Config(
                    "postgres timeline backend requires compiling acteon-server with --features postgres".into(),
                ))
            }
        }
        other => Err(ServerError::Config(format!(
            "unsupported timeline backend: {other}"
        ))),
    }
}

/// Initialize only the configured timeline projection store (and run its schema migrations).
///
/// Used by `acteon-server migrate` so schema creation does not require or lock a local ledger directory.
pub async fn create_store(
    config: &ActeonConfig,
    client: reqwest::Client,
) -> Result<Option<Arc<dyn TimelineStore>>, ServerError> {
    if !config.timeline.enabled {
        return Ok(None);
    }
    let settings = resolve_settings(config);
    Ok(Some(build_store(&settings, client).await?))
}

pub async fn create(
    config: &ActeonConfig,
    state: Arc<dyn acteon_state::StateStore>,
    client: reqwest::Client,
) -> Result<Option<Arc<TimelineService>>, ServerError> {
    if !config.timeline.enabled {
        return Ok(None);
    }
    if config.state.backend == "memory" && !config.timeline.allow_memory {
        return Err(ServerError::Config(
            "timeline requires durable shared state; allow_memory is for development only".into(),
        ));
    }
    let settings = resolve_settings(config);
    let fail = |e: acteon_timeline::Error| ServerError::Config(e.to_string());
    let store = build_store(&settings, client).await?;
    let ledger = Arc::new(
        DiskLedger::open(&settings.ledger.directory, settings.ledger.max_bytes).map_err(fail)?,
    );
    let archive: Option<Arc<dyn LedgerArchiveSink>> =
        if let Some(archive_config) = &settings.archive {
            #[cfg(feature = "timeline-archive")]
            {
                Some(Arc::new(
                    acteon_timeline::archive::ParquetArchive::new(archive_config).map_err(fail)?,
                ))
            }
            #[cfg(not(feature = "timeline-archive"))]
            {
                let _ = archive_config;
                return Err(ServerError::Config(
                    "archive requires the timeline-archive feature".into(),
                ));
            }
        } else {
            None
        };
    #[cfg(not(feature = "bus"))]
    if !settings.sources.is_empty() {
        return Err(ServerError::Config(
            "timeline sources require the bus feature".into(),
        ));
    }
    Ok(Some(Arc::new(
        TimelineService::new(store, ledger, state, settings, archive).map_err(fail)?,
    )))
}

pub fn spawn_maintenance(service: Arc<TimelineService>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            interval.tick().await;
            if let Err(error) = recover_replays(&service).await {
                tracing::error!(%error, "timeline replay recovery failed");
            }
            if let Err(error) = service.cleanup_archive().await {
                tracing::error!(%error, "timeline archive maintenance failed");
            }
            if let Err(error) = service.recover_all().await {
                tracing::error!(%error, "timeline recovery failed");
            }
            if let Err(error) = service.store.cleanup(chrono::Utc::now()).await {
                tracing::error!(%error, "timeline projection cleanup failed");
            }
            if let Err(error) = service.ledger.cleanup(chrono::Utc::now()).await {
                tracing::error!(%error, "timeline ledger cleanup failed");
            }
        }
    })
}

async fn recover_replays(service: &TimelineService) -> Result<(), acteon_timeline::Error> {
    let mut cursor = None;
    loop {
        let page = service
            .state
            .scan_keys_by_kind_page(
                acteon_state::KeyKind::Custom("timeline_replay".into()),
                cursor.as_deref(),
                100,
            )
            .await?;
        for (_, value) in page.entries {
            let mut job: crate::api::timeline::ReplayStatus = serde_json::from_str(&value)?;
            if job.status != "running" {
                continue;
            }
            match service.replay_local(&job.scope).await {
                Ok(count) => {
                    job.status = "complete".into();
                    job.processed = count;
                }
                Err(error) => {
                    tracing::error!(%error, "timeline replay recovery failed");
                    job.status = "failed".into();
                    job.error = Some("replay failed; inspect server logs".into());
                }
            }
            let key = crate::api::timeline::replay_key(&job.scope, &job.id);
            service
                .state
                .set(&key, &serde_json::to_string(&job)?, None)
                .await?;
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_backend_inheritance_copies_postgres_url_and_ssl_settings() {
        let config: ActeonConfig = toml::from_str(
            r#"
            [audit]
            enabled = true
            backend = "postgres"
            url = "postgres://user:pass@db.example:5432/acteon"
            ssl_mode = "verify-full"
            ssl_root_cert = "/etc/certs/ca.pem"
            ssl_cert = "/etc/certs/client.pem"
            ssl_key = "/etc/certs/client.key"

            [timeline]
            enabled = true
            backend = "audit"
            collection = "custom_timeline"
            "#,
        )
        .unwrap();

        let resolved = resolve_settings(&config);
        assert_eq!(resolved.backend, "postgres");
        assert_eq!(
            resolved.url.as_deref(),
            Some("postgres://user:pass@db.example:5432/acteon")
        );
        assert_eq!(resolved.collection, "custom_timeline");
        assert_eq!(resolved.ssl_mode.as_deref(), Some("verify-full"));
        assert_eq!(resolved.ssl_root_cert.as_deref(), Some("/etc/certs/ca.pem"));
        assert_eq!(resolved.ssl_cert.as_deref(), Some("/etc/certs/client.pem"));
        assert_eq!(resolved.ssl_key.as_deref(), Some("/etc/certs/client.key"));
    }

    #[test]
    fn explicit_timeline_postgres_fields_override_inherited_audit_settings() {
        let config: ActeonConfig = toml::from_str(
            r#"
            [audit]
            enabled = true
            backend = "postgres"
            url = "postgres://audit@db.example:5432/audit"
            ssl_mode = "prefer"

            [timeline]
            enabled = true
            backend = "audit"
            url = "postgres://timeline@db.example:5432/timeline"
            ssl_mode = "require"
            max_connections = 32
            "#,
        )
        .unwrap();

        let resolved = resolve_settings(&config);
        assert_eq!(resolved.backend, "postgres");
        assert_eq!(
            resolved.url.as_deref(),
            Some("postgres://timeline@db.example:5432/timeline")
        );
        assert_eq!(resolved.ssl_mode.as_deref(), Some("require"));
        assert_eq!(resolved.max_connections, Some(32));
    }

    #[tokio::test]
    async fn postgres_backend_errors_cleanly_when_unconfigured_or_feature_disabled() {
        let config: ActeonConfig = toml::from_str(
            r#"
            [state]
            backend = "redis"

            [timeline]
            enabled = true
            backend = "postgres"
            "#,
        )
        .unwrap();

        let err = create_store(&config, reqwest::Client::new())
            .await
            .err()
            .expect("postgres without URL or feature should fail");
        let message = err.to_string();
        #[cfg(feature = "postgres")]
        assert!(message.contains("timeline URL required"), "{message}");
        #[cfg(not(feature = "postgres"))]
        assert!(message.contains("--features postgres"), "{message}");
    }
}
