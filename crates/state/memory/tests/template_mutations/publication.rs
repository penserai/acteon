use super::*;

fn catalog(label: &str) -> (Template, TemplateProfile) {
    let mut template = template(&format!("template-{label}"));
    template.name = format!("message-{label}");
    template.labels.insert("_source".into(), "toml".into());
    let mut profile = profile(&format!("profile-{label}"));
    profile.labels.insert("_source".into(), "toml".into());
    profile.fields.insert(
        "body".into(),
        TemplateProfileField::Ref {
            template_ref: template.name.clone(),
        },
    );
    (template, profile)
}

async fn snapshot(store: &dyn StateStore) -> Vec<(String, String)> {
    let mut rows = store
        .scan_keys("_system", "_templates", KeyKind::Template, None)
        .await
        .unwrap();
    rows.extend(
        store
            .scan_keys("_system", "_templates", KeyKind::TemplateProfile, None)
            .await
            .unwrap(),
    );
    rows.sort();
    rows
}

#[tokio::test]
async fn lost_publication_responses_never_split_templates_from_profiles() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let inner = Arc::new(MemoryStateStore::new());
        let store = FaultStore::new(inner.clone());
        let (old_template, old_profile) = catalog("old");
        templates::publish_static_manifest(&store, &[old_template], &[old_profile])
            .await
            .unwrap();
        let before = snapshot(inner.as_ref()).await;
        let (template, profile) = catalog("new");
        store
            .fail_next(KeyKind::Template, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            templates::publish_static_manifest(
                &store,
                std::slice::from_ref(&template),
                std::slice::from_ref(&profile)
            )
            .await
            .is_err()
        );
        let applied = timing == FaultTiming::After;
        assert_eq!(
            templates::load::<Template>(inner.as_ref(), &template.id)
                .await
                .unwrap()
                .is_some(),
            applied
        );
        assert_eq!(
            templates::load::<TemplateProfile>(inner.as_ref(), &profile.id)
                .await
                .unwrap()
                .is_some(),
            applied
        );
        assert_eq!(
            templates::load::<Template>(inner.as_ref(), "template-old")
                .await
                .unwrap()
                .is_some(),
            !applied
        );
        if !applied {
            assert_eq!(snapshot(inner.as_ref()).await, before);
        }
        templates::publish_static_manifest(
            &store,
            std::slice::from_ref(&template),
            std::slice::from_ref(&profile),
        )
        .await
        .unwrap();
        let committed = snapshot(inner.as_ref()).await;
        let observed = inner
            .get_versioned(&templates::record_key::<Template>(&template.id))
            .await
            .unwrap();
        templates::publish_static_manifest(&store, std::slice::from_ref(&template), &[profile])
            .await
            .unwrap();
        assert_eq!(snapshot(inner.as_ref()).await, committed);
        assert_eq!(
            inner
                .get_versioned(&templates::record_key::<Template>(&template.id))
                .await
                .unwrap(),
            observed
        );
    }
}

#[tokio::test]
async fn static_deletion_cannot_break_an_api_managed_reference() {
    let store = MemoryStateStore::new();
    let (template, mut api_profile) = catalog("original");
    api_profile.labels.clear();
    templates::publish_static_manifest(&store, &[template], &[])
        .await
        .unwrap();
    templates::create(&store, &api_profile).await.unwrap();
    let before = snapshot(&store).await;
    assert!(matches!(
        templates::publish_static_manifest(&store, &[], &[]).await,
        Err(templates::CatalogError::Conflict(_))
    ));
    assert_eq!(snapshot(&store).await, before);
    let observed = templates::load::<TemplateProfile>(&store, &api_profile.id)
        .await
        .unwrap()
        .unwrap();
    templates::delete_observed(&store, &observed).await.unwrap();
    templates::publish_static_manifest(&store, &[], &[])
        .await
        .unwrap();
    assert_eq!(snapshot(&store).await, Vec::<(String, String)>::new());
}

#[tokio::test]
async fn an_api_reference_inserted_after_snapshot_blocks_the_entire_replacement() {
    let inner = Arc::new(MemoryStateStore::new());
    let (old, mut api_profile) = catalog("original");
    api_profile.labels.clear();
    templates::publish_static_manifest(inner.as_ref(), &[old], &[])
        .await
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
            let (template, profile) = catalog("replacement");
            templates::publish_static_manifest(store.as_ref(), &[template], &[profile]).await
        }
    });
    reached.await.unwrap();
    templates::create(inner.as_ref(), &api_profile)
        .await
        .unwrap();
    let accepted = snapshot(inner.as_ref()).await;
    resume.send(()).unwrap();
    assert!(matches!(
        pending.await.unwrap(),
        Err(templates::CatalogError::Conflict(_))
    ));
    assert_eq!(snapshot(inner.as_ref()).await, accepted);
}

#[tokio::test]
async fn competing_reloads_cannot_leave_a_hybrid_reference_graph() {
    let inner = Arc::new(MemoryStateStore::new());
    let (template, profile) = catalog("original");
    templates::publish_static_manifest(inner.as_ref(), &[template], &[profile])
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
        async move {
            let (template, profile) = catalog("last");
            templates::publish_static_manifest(store.as_ref(), &[template], &[profile])
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    let (template, profile) = catalog("intermediate");
    templates::publish_static_manifest(inner.as_ref(), &[template], &[profile])
        .await
        .unwrap();
    resume.send(()).unwrap();
    pending.await.unwrap();
    assert!(
        templates::load::<Template>(inner.as_ref(), "template-last")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        templates::load::<TemplateProfile>(inner.as_ref(), "profile-last")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        templates::load::<Template>(inner.as_ref(), "template-intermediate")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        templates::load::<TemplateProfile>(inner.as_ref(), "profile-intermediate")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn bad_or_conflicting_manifests_do_not_publish_valid_earlier_entries() {
    let store = MemoryStateStore::new();
    let api = template("api");
    templates::create(&store, &api).await.unwrap();
    let before = snapshot(&store).await;
    let (valid, mut unresolved) = catalog("valid");
    unresolved.fields.insert(
        "body".into(),
        TemplateProfileField::Ref {
            template_ref: "missing".into(),
        },
    );
    assert!(
        templates::publish_static_manifest(&store, std::slice::from_ref(&valid), &[unresolved])
            .await
            .is_err()
    );
    assert_eq!(snapshot(&store).await, before);
    let mut conflict = valid.clone();
    conflict.id = "conflict".into();
    conflict.name = api.name;
    assert!(
        templates::publish_static_manifest(&store, &[valid.clone(), conflict], &[])
            .await
            .is_err()
    );
    assert_eq!(snapshot(&store).await, before);
    assert!(
        templates::publish_static_manifest(&store, &[valid.clone(), valid], &[])
            .await
            .is_err()
    );
    assert_eq!(snapshot(&store).await, before);
}

#[tokio::test]
async fn a_large_catalog_can_publish_small_edits_but_not_partial_oversized_replacements() {
    let store = MemoryStateStore::new();
    let mut records: Vec<_> = (0..33)
        .map(|number| catalog(&number.to_string()).0)
        .collect();
    assert!(
        templates::publish_static_manifest(&store, &records, &[])
            .await
            .is_err()
    );
    assert_eq!(snapshot(&store).await, Vec::<(String, String)>::new());
    let error = templates::publish_static_manifest(&store, &records[..22], &[])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("including scoped discovery"));
    assert!(
        store
            .scan_keys_by_kind(KeyKind::Custom("catalog_discovery_v1_template".into()))
            .await
            .unwrap()
            .is_empty()
    );
    templates::publish_static_manifest(&store, &records[..21], &[])
        .await
        .unwrap();
    templates::publish_static_manifest(&store, &records, &[])
        .await
        .unwrap();
    records[0].content = "updated".into();
    templates::publish_static_manifest(&store, &records, &[])
        .await
        .unwrap();
    let before = snapshot(&store).await;
    assert_eq!(
        templates::load::<Template>(&store, &records[0].id)
            .await
            .unwrap()
            .unwrap()
            .value()
            .content,
        "updated"
    );
    assert!(
        templates::publish_static_manifest(&store, &[], &[])
            .await
            .is_err()
    );
    assert_eq!(snapshot(&store).await, before);
}
