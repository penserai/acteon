use std::collections::HashMap;

use acteon_core::{Template, TemplateProfile, TemplateProfileField};
use chrono::Utc;

use super::catalog_discovery::assert_hint;
use crate::{StateError, StateStore, templates};

fn template(id: &str, name: &str) -> Template {
    Template {
        id: id.into(),
        name: name.into(),
        namespace: "catalog-test".into(),
        tenant: "tenant".into(),
        content: "Hello {{ name }}".into(),
        description: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        labels: HashMap::new(),
    }
}

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    verify(store)
        .await
        .map_err(|error| StateError::Backend(error.to_string()))
}

async fn verify(store: &dyn StateStore) -> Result<(), templates::CatalogError> {
    let original = template("catalog-original", "original");
    templates::create(store, &original).await?;
    assert_hint(
        store,
        &templates::record_key::<Template>(&original.id),
        &original.namespace,
        &original.tenant,
        true,
    )
    .await?;
    assert!(
        templates::create(store, &template("duplicate", "original"))
            .await
            .is_err()
    );
    let mut profile = TemplateProfile {
        id: "catalog-profile".into(),
        name: "profile".into(),
        namespace: "catalog-test".into(),
        tenant: "tenant".into(),
        fields: [(
            "body".into(),
            TemplateProfileField::Ref {
                template_ref: "original".into(),
            },
        )]
        .into(),
        description: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        labels: HashMap::new(),
    };
    templates::create(store, &profile).await?;
    assert_hint(
        store,
        &templates::record_key::<TemplateProfile>(&profile.id),
        &profile.namespace,
        &profile.tenant,
        true,
    )
    .await?;
    let observed = templates::load::<Template>(store, &original.id)
        .await?
        .unwrap();
    assert!(templates::delete_observed(store, &observed).await.is_err());
    let observed_profile = templates::load::<TemplateProfile>(store, &profile.id)
        .await?
        .unwrap();
    profile.fields.clear();
    assert!(templates::replace_observed(store, &observed_profile, &profile).await?);
    assert!(templates::delete_observed(store, &observed).await?);
    let observed_profile = templates::load::<TemplateProfile>(store, &profile.id)
        .await?
        .unwrap();
    assert!(templates::delete_observed(store, &observed_profile).await?);

    assert_hint(
        store,
        &templates::record_key::<Template>(&original.id),
        &original.namespace,
        &original.tenant,
        false,
    )
    .await?;
    assert_hint(
        store,
        &templates::record_key::<TemplateProfile>(&profile.id),
        &profile.namespace,
        &profile.tenant,
        false,
    )
    .await?;

    verify_publication(store, profile).await
}

async fn verify_publication(
    store: &dyn StateStore,
    mut profile: TemplateProfile,
) -> Result<(), templates::CatalogError> {
    let api = template("catalog-api", "api");
    templates::create(store, &api).await?;
    let mut static_template = template("catalog-static", "static");
    static_template
        .labels
        .insert("_source".into(), "toml".into());
    profile.labels.insert("_source".into(), "toml".into());
    profile.fields.insert(
        "body".into(),
        TemplateProfileField::Ref {
            template_ref: "static".into(),
        },
    );
    templates::publish_static_manifest(store, &[static_template], &[profile]).await?;
    assert_hint(
        store,
        &templates::record_key::<Template>("catalog-static"),
        "catalog-test",
        "tenant",
        true,
    )
    .await?;
    assert_hint(
        store,
        &templates::record_key::<TemplateProfile>("catalog-profile"),
        "catalog-test",
        "tenant",
        true,
    )
    .await?;
    assert!(templates::load::<Template>(store, &api.id).await?.is_some());
    let report = templates::publish_static_manifest(store, &[], &[]).await?;
    assert_hint(
        store,
        &templates::record_key::<Template>("catalog-static"),
        "catalog-test",
        "tenant",
        false,
    )
    .await?;
    assert_hint(
        store,
        &templates::record_key::<TemplateProfile>("catalog-profile"),
        "catalog-test",
        "tenant",
        false,
    )
    .await?;
    assert_eq!(report.templates_deleted, 1);
    assert_eq!(report.profiles_deleted, 1);
    assert!(
        templates::load::<TemplateProfile>(store, "catalog-profile")
            .await?
            .is_none()
    );
    let observed_api = templates::load::<Template>(store, &api.id).await?.unwrap();
    assert!(templates::delete_observed(store, &observed_api).await?);
    Ok(())
}
