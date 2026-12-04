use super::*;
use std::sync::Arc;

use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
use acteon_state::{KeyKind, StateKey, bump_sync_version, sync_version_key};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use chrono::Utc;

use crate::{BackgroundConfig, BackgroundProcessor, Gateway, GatewayBuilder};

fn gateway(store: Arc<dyn StateStore>) -> Arc<Gateway> {
    Arc::new(
        GatewayBuilder::new()
            .state(store)
            .lock(Arc::new(MemoryDistributedLock::new()))
            .build()
            .unwrap(),
    )
}

#[tokio::test]
async fn version_gate_and_periodic_reconciliation_remain_independent() {
    let store = MemoryStateStore::new();
    let templates = Revisioned::new(SyncDomain::Templates, None::<i32>);
    let silences = Revisioned::new(SyncDomain::Silences, None::<i32>);
    let ticket = templates.begin_sync(&store, false).await.unwrap().unwrap();
    assert!(templates.install(&store, ticket, Some(1)).await.unwrap());
    assert!(templates.begin_sync(&store, false).await.unwrap().is_none());
    assert!(silences.begin_sync(&store, false).await.unwrap().is_some());
    let mut reconciled = false;
    for _ in 0..SYNC_RECONCILE_EVERY_N_TICKS {
        reconciled |= templates.begin_sync(&store, false).await.unwrap().is_some();
    }
    assert!(
        reconciled,
        "lost durable bumps still trigger periodic repair"
    );
    bump_sync_version(&store, SyncDomain::Templates)
        .await
        .unwrap();
    assert!(templates.begin_sync(&store, false).await.unwrap().is_some());
}

#[tokio::test]
async fn overlapping_sync_cannot_replace_an_installed_snapshot() {
    let store = MemoryStateStore::new();
    let cache = Revisioned::new(SyncDomain::Templates, None::<i32>);
    let older = cache.begin_sync(&store, false).await.unwrap().unwrap();
    let newer = cache.begin_sync(&store, false).await.unwrap().unwrap();
    assert!(cache.install(&store, newer, Some(2)).await.unwrap());
    assert!(!cache.install(&store, older, Some(1)).await.unwrap());
    assert_eq!(*cache.read(), Some(2));
    assert!(cache.begin_sync(&store, false).await.unwrap().is_some());
}

#[tokio::test]
async fn local_edit_after_final_version_read_is_fenced_at_install() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let cache = Arc::new(Revisioned::new(SyncDomain::Templates, None::<i32>));
    let ticket = cache
        .begin_sync(store.as_ref(), false)
        .await
        .unwrap()
        .unwrap();
    let (reached, resume) = store
        .pause_next_read(
            sync_version_key(SyncDomain::Templates).kind,
            ReadOperation::Get,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        let cache = cache.clone();
        async move {
            cache
                .install(store.as_ref(), ticket, Some(1))
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    cache.edit_local(|value| *value = Some(2));
    resume.send(()).unwrap();
    assert!(!pending.await.unwrap());
    assert_eq!(*cache.read(), Some(2));
}

#[tokio::test]
async fn version_read_failures_and_corruption_preserve_cache_and_retry() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = FaultStore::new(inner.clone());
    let cache = Revisioned::new(SyncDomain::Templates, Some(7));
    let key = sync_version_key(SyncDomain::Templates);
    store
        .fail_next_read(key.kind.clone(), ReadOperation::Get, FaultTiming::Before)
        .unwrap();
    assert!(cache.begin_sync(&store, false).await.is_err());
    let ticket = cache.begin_sync(&store, false).await.unwrap().unwrap();
    store
        .fail_next_read(key.kind.clone(), ReadOperation::Get, FaultTiming::Before)
        .unwrap();
    assert!(cache.install(&store, ticket, Some(8)).await.is_err());
    assert_eq!(*cache.read(), Some(7));
    assert!(cache.begin_sync(&store, false).await.unwrap().is_some());
    for invalid in ["invalid", "-1", "9223372036854775808"] {
        inner.set(&key, invalid, None).await.unwrap();
        assert!(cache.begin_sync(&store, false).await.is_err());
        assert_eq!(*cache.read(), Some(7));
    }
}

fn record(domain: SyncDomain, label: &str) -> (KeyKind, serde_json::Value) {
    let now = Utc::now();
    match domain {
        SyncDomain::Templates => (
            KeyKind::Template,
            serde_json::json!({
                "id": "template-id", "namespace": "ns", "tenant": "tenant", "name": "message",
                "content": label, "created_at": now, "updated_at": now
            }),
        ),
        SyncDomain::Silences => (
            KeyKind::Silence,
            serde_json::json!({
                "id": "silence-id", "namespace": "ns", "tenant": "tenant",
                "matchers": [{"name":"severity", "value":"critical", "op":"equal"}],
                "starts_at": now, "ends_at": now + chrono::Duration::hours(1),
                "created_by": "test", "comment": label, "created_at": now, "updated_at": now
            }),
        ),
        SyncDomain::TimeIntervals => (
            KeyKind::TimeInterval,
            serde_json::json!({
                "namespace": "ns", "tenant": "tenant", "name": "window", "time_ranges": [{}],
                "description": label, "created_by": "test", "created_at": now, "updated_at": now
            }),
        ),
    }
}

fn edit_cache(gateway: &Gateway, domain: SyncDomain, label: &str) {
    let (_, value) = record(domain, label);
    match domain {
        SyncDomain::Templates => gateway.set_template(serde_json::from_value(value).unwrap()),
        SyncDomain::Silences => gateway
            .upsert_silence_cache(serde_json::from_value(value).unwrap())
            .unwrap(),
        SyncDomain::TimeIntervals => gateway
            .upsert_time_interval_cache(serde_json::from_value(value).unwrap())
            .unwrap(),
    }
}

fn cached_label(gateway: &Gateway, domain: SyncDomain) -> String {
    match domain {
        SyncDomain::Templates => gateway.templates_for_scope("ns", "tenant")["message"]
            .content
            .clone(),
        SyncDomain::Silences => gateway.list_silences(Some("ns"), Some("tenant"))[0]
            .comment
            .clone(),
        SyncDomain::TimeIntervals => gateway.list_time_intervals(Some("ns"), Some("tenant"))[0]
            .description
            .clone()
            .unwrap(),
    }
}

fn processor(gateway: Arc<Gateway>, store: Arc<dyn StateStore>) -> BackgroundProcessor {
    let (_, rx) = tokio::sync::mpsc::channel(1);
    BackgroundProcessor::new(
        BackgroundConfig::default(),
        gateway.group_manager(),
        store,
        gateway.metrics.clone(),
        vec![],
        rx,
    )
    .with_gateway(gateway)
}

async fn refresh(
    gateway: Arc<Gateway>,
    store: Arc<dyn StateStore>,
    domain: SyncDomain,
    bounded: bool,
) {
    if bounded {
        let mut processor = processor(gateway, store);
        match domain {
            SyncDomain::Templates => {
                processor.sync_templates_from_store_bounded().await.unwrap();
                processor.sync_templates_from_store_bounded().await.unwrap();
            }
            SyncDomain::Silences => processor.sync_silences_from_store_bounded().await.unwrap(),
            SyncDomain::TimeIntervals => processor
                .sync_time_intervals_from_store_bounded()
                .await
                .unwrap(),
        }
    } else {
        match domain {
            SyncDomain::Templates => gateway.sync_templates_from_store().await.unwrap(),
            SyncDomain::Silences => gateway.sync_silences_from_store().await.unwrap(),
            SyncDomain::TimeIntervals => gateway.sync_time_intervals_from_store().await.unwrap(),
        };
    }
}

#[tokio::test]
async fn scans_cannot_overwrite_local_edits_or_publish_changed_remote_versions() {
    for bounded in [false, true] {
        for local in [false, true] {
            for domain in [
                SyncDomain::Templates,
                SyncDomain::Silences,
                SyncDomain::TimeIntervals,
            ] {
                let inner = Arc::new(MemoryStateStore::new());
                let store = Arc::new(FaultStore::new(inner.clone()));
                let gw = gateway(store.clone());
                let (kind, old) = record(domain, "old");
                let key = StateKey::new("ns", "tenant", kind.clone(), "record");
                inner.set(&key, &old.to_string(), None).await.unwrap();
                refresh(gw.clone(), store.clone(), domain, false).await;
                // Request another scan after warming the durable observation.
                bump_sync_version(inner.as_ref(), domain).await.unwrap();
                let operation = if bounded {
                    ReadOperation::ScanByKindBounded
                } else {
                    ReadOperation::ScanByKind
                };
                let (reached, resume) = store
                    .pause_next_read(kind, operation, FaultTiming::After)
                    .unwrap();
                let pending = tokio::spawn(refresh(gw.clone(), store.clone(), domain, bounded));
                tokio::time::timeout(std::time::Duration::from_secs(5), reached)
                    .await
                    .unwrap()
                    .unwrap();
                inner
                    .set(&key, &record(domain, "new").1.to_string(), None)
                    .await
                    .unwrap();
                if local {
                    // Intentionally lose the durable bump: local generation is
                    // independently sufficient to preserve an acknowledged edit.
                    edit_cache(&gw, domain, "new");
                } else {
                    bump_sync_version(inner.as_ref(), domain).await.unwrap();
                }
                resume.send(()).unwrap();
                pending.await.unwrap();
                assert_eq!(
                    cached_label(&gw, domain),
                    if local { "new" } else { "old" },
                    "domain={domain:?}, local={local}, bounded={bounded}"
                );
                refresh(gw.clone(), store, domain, bounded).await;
                assert_eq!(cached_label(&gw, domain), "new");
            }
        }
    }
}

#[tokio::test]
async fn template_profile_scan_rejects_a_mixed_revision() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let gw = gateway(store.clone());
    let key = StateKey::new("ns", "tenant", KeyKind::Template, "record");
    inner
        .set(
            &key,
            &record(SyncDomain::Templates, "old").1.to_string(),
            None,
        )
        .await
        .unwrap();
    gw.sync_templates_from_store().await.unwrap();
    bump_sync_version(inner.as_ref(), SyncDomain::Templates)
        .await
        .unwrap();
    let mut processor = processor(gw.clone(), store);
    // First phase completes, then another replica changes the configuration.
    processor.sync_templates_from_store_bounded().await.unwrap();
    inner
        .set(
            &key,
            &record(SyncDomain::Templates, "new").1.to_string(),
            None,
        )
        .await
        .unwrap();
    bump_sync_version(inner.as_ref(), SyncDomain::Templates)
        .await
        .unwrap();
    processor.sync_templates_from_store_bounded().await.unwrap();
    assert_eq!(cached_label(&gw, SyncDomain::Templates), "old");
    processor.sync_templates_from_store_bounded().await.unwrap();
    processor.sync_templates_from_store_bounded().await.unwrap();
    assert_eq!(cached_label(&gw, SyncDomain::Templates), "new");
}

#[tokio::test]
async fn late_scans_cannot_resurrect_locally_deleted_configuration() {
    for bounded in [false, true] {
        for domain in [
            SyncDomain::Templates,
            SyncDomain::Silences,
            SyncDomain::TimeIntervals,
        ] {
            let inner = Arc::new(MemoryStateStore::new());
            let store = Arc::new(FaultStore::new(inner.clone()));
            let gw = gateway(store.clone());
            let (kind, value) = record(domain, "old");
            let key = StateKey::new("ns", "tenant", kind.clone(), "record");
            inner.set(&key, &value.to_string(), None).await.unwrap();
            edit_cache(&gw, domain, "old");
            let operation = if bounded {
                ReadOperation::ScanByKindBounded
            } else {
                ReadOperation::ScanByKind
            };
            let (reached, resume) = store
                .pause_next_read(kind, operation, FaultTiming::After)
                .unwrap();
            let pending = tokio::spawn(refresh(gw.clone(), store.clone(), domain, bounded));
            reached.await.unwrap();
            inner.delete(&key).await.unwrap();
            match domain {
                SyncDomain::Templates => {
                    gw.remove_template("ns", "tenant", "message");
                }
                SyncDomain::Silences => gw.remove_silence_cache("ns", "tenant", "silence-id"),
                SyncDomain::TimeIntervals => {
                    gw.remove_time_interval_cache("ns", "tenant", "window")
                }
            }
            resume.send(()).unwrap();
            pending.await.unwrap();
            let count = match domain {
                SyncDomain::Templates => gw.templates_for_scope("ns", "tenant").len(),
                SyncDomain::Silences => gw.silence_cache_size(),
                SyncDomain::TimeIntervals => gw.time_interval_cache_size(),
            };
            assert_eq!(count, 0, "domain={domain:?}, bounded={bounded}");
        }
    }
}

async fn publish_catalog(gateway: &Gateway, label: &str) {
    let template = record(SyncDomain::Templates, label).1;
    let now = Utc::now();
    let profile = serde_json::json!({
        "id": "profile-id", "namespace": "ns", "tenant": "tenant", "name": "profile",
        "fields": {"body": {"$ref": "message"}}, "description": label,
        "created_at": now, "updated_at": now,
    });
    let ticket = gateway
        .configuration
        .templates
        .begin_sync(gateway.state.as_ref(), true)
        .await
        .unwrap()
        .unwrap();
    gateway
        .install_template_sync_snapshot(
            vec![("template".into(), template.to_string())],
            vec![("profile".into(), profile.to_string())],
            ticket,
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rendering_reads_templates_and_profiles_from_one_publication() {
    let gw = gateway(Arc::new(MemoryStateStore::new()));
    publish_catalog(&gw, "initial").await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let writer = tokio::spawn({
        let gw = gw.clone();
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            for revision in 0..100 {
                publish_catalog(&gw, &revision.to_string()).await;
                tokio::task::yield_now().await;
            }
        }
    });
    barrier.wait().await;
    for _ in 0..1_000 {
        let (profile, templates) = gw
            .template_render_snapshot("ns", "tenant", "profile")
            .unwrap();
        let rendered = crate::template_engine::render_profile(
            &profile,
            &templates,
            &serde_json::json!({}),
            &[],
        )
        .unwrap();
        assert_eq!(rendered.fields["body"], profile.description.unwrap());
        tokio::task::yield_now().await;
    }
    writer.await.unwrap();
}

fn with_local_definition(
    builder: GatewayBuilder,
    domain: SyncDomain,
    value: serde_json::Value,
) -> GatewayBuilder {
    match domain {
        SyncDomain::Templates => builder.template(serde_json::from_value(value).unwrap()),
        SyncDomain::Silences => builder.silences(vec![serde_json::from_value(value).unwrap()]),
        SyncDomain::TimeIntervals => {
            builder.time_intervals(vec![serde_json::from_value(value).unwrap()])
        }
    }
}

fn remove_local_definition(gateway: &Gateway, domain: SyncDomain) {
    match domain {
        SyncDomain::Templates => {
            gateway.remove_template("ns", "tenant", "message");
        }
        SyncDomain::Silences => gateway.remove_silence_cache("ns", "tenant", "silence-id"),
        SyncDomain::TimeIntervals => gateway.remove_time_interval_cache("ns", "tenant", "window"),
    }
}

#[tokio::test]
async fn builder_and_runtime_definitions_survive_refresh_and_removal_reveals_durable_state() {
    for bounded in [false, true] {
        for domain in [
            SyncDomain::Templates,
            SyncDomain::Silences,
            SyncDomain::TimeIntervals,
        ] {
            let store = Arc::new(MemoryStateStore::new());
            let builder = GatewayBuilder::new()
                .state(store.clone())
                .lock(Arc::new(MemoryDistributedLock::new()));
            let gateway = Arc::new(
                with_local_definition(builder, domain, record(domain, "local").1)
                    .build()
                    .unwrap(),
            );
            // An empty store must not erase explicit builder configuration.
            refresh(gateway.clone(), store.clone(), domain, bounded).await;
            assert_eq!(cached_label(&gateway, domain), "local");
            let (kind, remote) = record(domain, "remote");
            let key = StateKey::new("ns", "tenant", kind, "record");
            store.set(&key, &remote.to_string(), None).await.unwrap();
            bump_sync_version(store.as_ref(), domain).await.unwrap();
            refresh(gateway.clone(), store.clone(), domain, bounded).await;
            assert_eq!(cached_label(&gateway, domain), "local");
            edit_cache(&gateway, domain, "local edit");
            store
                .set(&key, &record(domain, "remote edit").1.to_string(), None)
                .await
                .unwrap();
            bump_sync_version(store.as_ref(), domain).await.unwrap();
            refresh(gateway.clone(), store.clone(), domain, bounded).await;
            assert_eq!(cached_label(&gateway, domain), "local edit");
            remove_local_definition(&gateway, domain);
            assert_eq!(cached_label(&gateway, domain), "remote edit");
            store.delete(&key).await.unwrap();
            bump_sync_version(store.as_ref(), domain).await.unwrap();
            refresh(gateway.clone(), store.clone(), domain, bounded).await;
            let count = match domain {
                SyncDomain::Templates => gateway.templates_for_scope("ns", "tenant").len(),
                SyncDomain::Silences => gateway.silence_cache_size(),
                SyncDomain::TimeIntervals => gateway.time_interval_cache_size(),
            };
            assert_eq!(count, 0);
        }
    }
}

#[tokio::test]
async fn local_template_and_profile_ownership_share_a_composed_render_snapshot() {
    let store = Arc::new(MemoryStateStore::new());
    let template = serde_json::from_value(record(SyncDomain::Templates, "local body").1).unwrap();
    let now = Utc::now();
    let mut profile = acteon_core::TemplateProfile {
        id: "profile".into(),
        name: "profile".into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        fields: HashMap::from([(
            "body".into(),
            acteon_core::TemplateProfileField::Ref {
                template_ref: "message".into(),
            },
        )]),
        description: Some("local profile".into()),
        created_at: now,
        updated_at: now,
        labels: HashMap::new(),
    };
    let gateway = GatewayBuilder::new()
        .state(store.clone())
        .lock(Arc::new(MemoryDistributedLock::new()))
        .template(template)
        .template_profile(profile.clone())
        .build()
        .unwrap();
    gateway.sync_templates_from_store().await.unwrap();
    let (local, templates) = gateway
        .template_render_snapshot("ns", "tenant", "profile")
        .unwrap();
    assert_eq!(local.description.as_deref(), Some("local profile"));
    assert_eq!(templates["message"].content, "local body");
    let (kind, remote) = record(SyncDomain::Templates, "remote body");
    store
        .set(
            &StateKey::new("ns", "tenant", kind, "record"),
            &remote.to_string(),
            None,
        )
        .await
        .unwrap();
    profile.description = Some("remote profile".into());
    store
        .set(
            &StateKey::new("ns", "tenant", KeyKind::TemplateProfile, "profile"),
            &serde_json::to_string(&profile).unwrap(),
            None,
        )
        .await
        .unwrap();
    bump_sync_version(store.as_ref(), SyncDomain::Templates)
        .await
        .unwrap();
    gateway.sync_templates_from_store().await.unwrap();
    let (local, templates) = gateway
        .template_render_snapshot("ns", "tenant", "profile")
        .unwrap();
    assert_eq!(local.description.as_deref(), Some("local profile"));
    assert_eq!(templates["message"].content, "local body");
    gateway.remove_template_profile("ns", "tenant", "profile");
    gateway.remove_template("ns", "tenant", "message");
    let (remote, templates) = gateway
        .template_render_snapshot("ns", "tenant", "profile")
        .unwrap();
    assert_eq!(remote.description.as_deref(), Some("remote profile"));
    assert_eq!(templates["message"].content, "remote body");
}

#[tokio::test]
async fn local_silence_removal_respects_the_exact_tenant() {
    let gateway = gateway(Arc::new(MemoryStateStore::new()));
    edit_cache(&gateway, SyncDomain::Silences, "local");
    gateway.remove_silence_cache("ns", "other", "silence-id");
    assert_eq!(cached_label(&gateway, SyncDomain::Silences), "local");
    let mut other = gateway.list_silences(Some("ns"), Some("tenant"))[0].clone();
    other.tenant = "other".into();
    other.comment = "other local".into();
    gateway.upsert_silence_cache(other).unwrap();
    assert_eq!(cached_label(&gateway, SyncDomain::Silences), "local");
    gateway.sync_silences_from_store().await.unwrap();
    assert_eq!(cached_label(&gateway, SyncDomain::Silences), "local");
    assert_eq!(gateway.list_silences(Some("ns"), None).len(), 2);
    gateway.remove_silence_cache("ns", "other", "silence-id");
    assert_eq!(gateway.list_silences(Some("ns"), None).len(), 1);
    assert_eq!(cached_label(&gateway, SyncDomain::Silences), "local");
}
