use std::collections::HashMap;
use std::sync::Arc;

use acteon_core::{Template, TemplateProfile, TemplateProfileField};
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation};
use acteon_state::{KeyKind, StateStore, SyncDomain, read_sync_version, templates};
use acteon_state_memory::MemoryStateStore;
use chrono::Utc;

#[path = "template_mutations/publication.rs"]
mod publication;

fn template(id: &str) -> Template {
    Template {
        id: id.into(),
        name: "message".into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        content: "Hello {{ name }}".into(),
        description: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        labels: HashMap::new(),
    }
}

fn profile(id: &str) -> TemplateProfile {
    TemplateProfile {
        id: id.into(),
        name: "email".into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        fields: HashMap::from([(
            "body".into(),
            TemplateProfileField::Ref {
                template_ref: "message".into(),
            },
        )]),
        description: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        labels: HashMap::new(),
    }
}

#[tokio::test]
async fn concurrent_name_creators_cannot_leave_an_orphan_or_replace_the_winner() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Template,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        async move { templates::create(store.as_ref(), &template("first")).await }
    });
    reached.await.unwrap();
    templates::create(inner.as_ref(), &template("winner"))
        .await
        .unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        pending.await.unwrap(),
        Err(templates::CatalogError::Conflict(_))
    ));
    assert!(
        templates::load::<Template>(inner.as_ref(), "first")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        inner
            .get(&templates::name_key::<Template>("ns", "tenant", "message"))
            .await
            .unwrap()
            .as_deref(),
        Some("winner")
    );
}

#[tokio::test]
async fn interrupted_creation_commits_canonical_name_and_publication_together() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let inner = Arc::new(MemoryStateStore::new());
        let store = FaultStore::new(inner.clone());
        store
            .fail_next(KeyKind::Template, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            templates::create(&store, &template("template"))
                .await
                .is_err()
        );
        let present = templates::load::<Template>(inner.as_ref(), "template")
            .await
            .unwrap()
            .is_some();
        assert_eq!(present, timing == FaultTiming::After);
        assert_eq!(
            inner
                .get(&templates::name_key::<Template>("ns", "tenant", "message"))
                .await
                .unwrap()
                .is_some(),
            present
        );
        assert_eq!(
            read_sync_version(inner.as_ref(), SyncDomain::Templates)
                .await
                .unwrap(),
            i64::from(present)
        );
    }
}

#[tokio::test]
async fn references_are_checked_against_durable_state_without_a_replica_cache() {
    let store = MemoryStateStore::new();
    templates::create(&store, &template("template"))
        .await
        .unwrap();
    templates::create(&store, &profile("profile"))
        .await
        .unwrap();
    let observed = templates::load::<Template>(&store, "template")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        templates::delete_observed(&store, &observed).await,
        Err(templates::CatalogError::Conflict(_))
    ));
    let observed_profile = templates::load::<TemplateProfile>(&store, "profile")
        .await
        .unwrap()
        .unwrap();
    assert!(
        templates::delete_observed(&store, &observed_profile)
            .await
            .unwrap()
    );
    assert!(templates::delete_observed(&store, &observed).await.unwrap());
}

#[tokio::test]
async fn profile_insertion_after_reference_scan_fences_template_deletion() {
    let inner = Arc::new(MemoryStateStore::new());
    templates::create(inner.as_ref(), &template("template"))
        .await
        .unwrap();
    let observed = templates::load::<Template>(inner.as_ref(), "template")
        .await
        .unwrap()
        .unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::TemplateProfile,
            ReadOperation::ScanScoped,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        async move {
            templates::delete_observed(store.as_ref(), &observed)
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    templates::create(inner.as_ref(), &profile("profile"))
        .await
        .unwrap();
    resume.send(()).unwrap();
    assert!(!pending.await.unwrap());
    let observed = templates::load::<Template>(inner.as_ref(), "template")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        templates::delete_observed(inner.as_ref(), &observed).await,
        Err(templates::CatalogError::Conflict(_))
    ));
}

#[tokio::test]
async fn template_deletion_after_reference_scan_fences_profile_creation() {
    let inner = Arc::new(MemoryStateStore::new());
    templates::create(inner.as_ref(), &template("template"))
        .await
        .unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Template,
            ReadOperation::ScanScoped,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        async move { templates::create(store.as_ref(), &profile("profile")).await }
    });
    reached.await.unwrap();
    let observed = templates::load::<Template>(inner.as_ref(), "template")
        .await
        .unwrap()
        .unwrap();
    assert!(
        templates::delete_observed(inner.as_ref(), &observed)
            .await
            .unwrap()
    );
    resume.send(()).unwrap();
    assert!(matches!(
        pending.await.unwrap(),
        Err(templates::CatalogError::Invalid(_))
    ));
    assert!(
        templates::load::<TemplateProfile>(inner.as_ref(), "profile")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        inner
            .get(&templates::name_key::<TemplateProfile>(
                "ns", "tenant", "email"
            ))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn stale_mutations_cannot_replace_or_delete_a_recreated_identity() {
    let store = MemoryStateStore::new();
    let original = template("reused");
    templates::create(&store, &original).await.unwrap();
    let observed = templates::load::<Template>(&store, "reused")
        .await
        .unwrap()
        .unwrap();
    assert!(templates::delete_observed(&store, &observed).await.unwrap());
    let mut replacement = original.clone();
    replacement.tenant = "other".into();
    templates::create(&store, &replacement).await.unwrap();
    let mut stale_patch = original;
    stale_patch.content = "stale".into();
    assert!(
        !templates::replace_observed(&store, &observed, &stale_patch)
            .await
            .unwrap()
    );
    assert!(!templates::delete_observed(&store, &observed).await.unwrap());
    assert_eq!(
        templates::load::<Template>(&store, "reused")
            .await
            .unwrap()
            .unwrap()
            .value()
            .tenant,
        "other"
    );
    assert_eq!(
        store
            .get(&templates::name_key::<Template>("ns", "other", "message"))
            .await
            .unwrap()
            .as_deref(),
        Some("reused")
    );
}

#[tokio::test]
async fn profile_update_cannot_add_a_reference_to_a_concurrently_deleted_template() {
    let inner = Arc::new(MemoryStateStore::new());
    templates::create(inner.as_ref(), &template("template"))
        .await
        .unwrap();
    let mut original = profile("profile");
    original.fields.clear();
    templates::create(inner.as_ref(), &original).await.unwrap();
    let observed = templates::load::<TemplateProfile>(inner.as_ref(), "profile")
        .await
        .unwrap()
        .unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Template,
            ReadOperation::ScanScoped,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        async move {
            templates::replace_observed(store.as_ref(), &observed, &profile("profile"))
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    let observed = templates::load::<Template>(inner.as_ref(), "template")
        .await
        .unwrap()
        .unwrap();
    assert!(
        templates::delete_observed(inner.as_ref(), &observed)
            .await
            .unwrap()
    );
    resume.send(()).unwrap();
    assert!(!pending.await.unwrap());
    let current = templates::load::<TemplateProfile>(inner.as_ref(), "profile")
        .await
        .unwrap()
        .unwrap();
    assert!(current.value().fields.is_empty());
    assert!(matches!(
        templates::replace_observed(inner.as_ref(), &current, &profile("profile")).await,
        Err(templates::CatalogError::Invalid(_))
    ));
}

#[tokio::test]
async fn legacy_orphans_still_own_names_and_foreign_scopes_cannot_supply_references() {
    let store = MemoryStateStore::new();
    let original = template("orphan");
    store
        .set(
            &templates::record_key::<Template>(&original.id),
            &serde_json::to_string(&original).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        templates::create(&store, &template("duplicate")).await,
        Err(templates::CatalogError::Conflict(_))
    ));
    templates::create(&store, &profile("profile"))
        .await
        .unwrap();
    let mut foreign = profile("foreign-profile");
    foreign.tenant = "other".into();
    store
        .set(
            &templates::name_key::<Template>("ns", "other", "message"),
            "orphan",
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        templates::create(&store, &foreign).await,
        Err(templates::CatalogError::Invalid(_))
    ));
}

#[tokio::test]
async fn removing_a_legacy_duplicate_preserves_the_surviving_name_index() {
    let store = MemoryStateStore::new();
    templates::create(&store, &template("winner"))
        .await
        .unwrap();
    let orphan = template("orphan");
    store
        .set(
            &templates::record_key::<Template>("orphan"),
            &serde_json::to_string(&orphan).unwrap(),
            None,
        )
        .await
        .unwrap();
    let observed = templates::load::<Template>(&store, "orphan")
        .await
        .unwrap()
        .unwrap();
    assert!(templates::delete_observed(&store, &observed).await.unwrap());
    assert_eq!(
        store
            .get(&templates::name_key::<Template>("ns", "tenant", "message"))
            .await
            .unwrap()
            .as_deref(),
        Some("winner")
    );
    templates::create(&store, &profile("profile"))
        .await
        .unwrap();
}
