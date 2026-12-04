use super::template_consistency::{replica, request};
use acteon_state::{
    KeyKind, StateStore, retention,
    testing::faults::{FaultStore, FaultTiming, ReadOperation},
};
use acteon_state_memory::MemoryStateStore;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

#[tokio::test]
async fn competing_retention_creates_return_conflict_without_orphans() {
    let store = Arc::new(MemoryStateStore::new());
    let (app, _) = replica(store.clone());
    let (a, b) = tokio::join!(
        request(
            app.clone(),
            "POST",
            "/v1/retention",
            json!({"description":"first"})
        ),
        request(
            app.clone(),
            "POST",
            "/v1/retention",
            json!({"description":"second"})
        )
    );
    assert_ne!(a.0 == StatusCode::CREATED, b.0 == StatusCode::CREATED);
    let (winner, loser) = if a.0 == StatusCode::CREATED {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(loser.0, StatusCode::CONFLICT);
    let mut path = "/v1/retention".to_owned();
    let listing = loop {
        let (status, listing) = request(app.clone(), "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        if !listing["policies"].as_array().unwrap().is_empty() {
            break listing;
        }
        let cursor = listing["next_cursor"]
            .as_str()
            .expect("empty discovery must continue");
        path = format!(
            "/v1/retention?{}",
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("cursor", cursor)
                .finish()
        );
    };
    assert_eq!(listing["policies"].as_array().unwrap().len(), 1);
    assert_eq!(
        store
            .get(&retention::index_key("default", "default"))
            .await
            .unwrap()
            .unwrap(),
        winner.1["id"].as_str().unwrap()
    );
}

#[tokio::test]
async fn retention_patches_retry_without_losing_concurrent_fields() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let (app, _) = replica(store.clone());
    let (status, original) = request(app.clone(), "POST", "/v1/retention", json!({})).await;
    assert_eq!(status, StatusCode::CREATED);
    let path = format!("/v1/retention/{}", original["id"].as_str().unwrap());
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Retention,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let app = app.clone();
        let path = path.clone();
        async move { request(app, "PUT", &path, json!({"description":"delayed"})).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), reached)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        request(app.clone(), "PUT", &path, json!({"compliance_hold":true}))
            .await
            .0,
        StatusCode::OK
    );
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    let (_, current) = request(app, "GET", &path, Value::Null).await;
    assert_eq!(current["compliance_hold"], true);
    assert_eq!(current["description"], "delayed");
}

#[tokio::test]
async fn retention_mutations_reauthorize_recreated_foreign_records() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    for method in ["PUT", "DELETE"] {
        let inner = Arc::new(MemoryStateStore::new());
        let store = Arc::new(FaultStore::new(inner.clone()));
        let now = chrono::Utc::now();
        let original: acteon_core::RetentionPolicy = serde_json::from_value(json!({"id":"recreated", "namespace":"notifications", "tenant":"tenant-1", "created_at":now, "updated_at":now})).unwrap();
        retention::create(inner.as_ref(), &original).await.unwrap();
        let mut state = super::build_test_state_with_auth(vec![super::default_test_grant()]);
        let (_, gateway) = replica(store.clone());
        state.gateway = gateway.clone();
        state.metrics = gateway.metrics_arc();
        let app = super::build_app(state);
        let (reached, resume) = store
            .pause_next_read(
                KeyKind::Retention,
                ReadOperation::GetVersioned,
                FaultTiming::After,
            )
            .unwrap();
        let pending = tokio::spawn(async move {
            app.oneshot(
                Request::builder()
                    .method(method)
                    .uri("/v1/retention/recreated")
                    .header("authorization", "Bearer test-raw-key")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"description":"unauthorized patch"}"#))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        let observed = retention::load(inner.as_ref(), "recreated")
            .await
            .unwrap()
            .unwrap();
        assert!(
            retention::delete_observed(inner.as_ref(), &observed)
                .await
                .unwrap()
        );
        let mut replacement = original;
        replacement.tenant = "tenant-2".into();
        retention::create(inner.as_ref(), &replacement)
            .await
            .unwrap();
        resume.send(()).unwrap();
        assert_eq!(pending.await.unwrap(), StatusCode::FORBIDDEN);
        let current = retention::load(inner.as_ref(), "recreated")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.value().tenant, "tenant-2");
        assert!(current.value().description.is_none());
    }
}

#[tokio::test]
async fn deleting_a_legacy_duplicate_preserves_the_survivor_and_audit_authority() {
    let store = Arc::new(MemoryStateStore::new());
    let (app, gateway, audit) = audited_replica(store.clone());
    let (status, current) = request(
        app.clone(),
        "POST",
        "/v1/retention",
        json!({"compliance_hold":true}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let mut duplicate = retention::load(store.as_ref(), current["id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap()
        .value()
        .clone();
    duplicate.id = "legacy-duplicate".into();
    store
        .set(
            &retention::policy_key(&duplicate.id),
            &serde_json::to_string(&duplicate).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        request(app, "DELETE", "/v1/retention/legacy-duplicate", Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(gateway.retention_policies().is_empty());
    assert!(
        audit_record(&gateway, audit.as_ref())
            .await
            .expires_at
            .is_none()
    );
    assert_eq!(
        store
            .get(&retention::index_key("default", "default"))
            .await
            .unwrap()
            .unwrap(),
        current["id"].as_str().unwrap()
    );
}

#[tokio::test]
async fn late_retention_response_cannot_restore_old_audit_expiry() {
    use acteon_state::testing::faults::WriteOperation;
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (app, gateway, audit) = audited_replica(store.clone());
    let (_, record) = request(app.clone(), "POST", "/v1/retention", json!({})).await;
    assert!(
        audit_record(&gateway, audit.as_ref())
            .await
            .expires_at
            .is_some()
    );
    let id = record["id"].as_str().unwrap().to_owned();
    let path = format!("/v1/retention/{id}");
    let resume = store
        .pause_next(
            KeyKind::Retention,
            WriteOperation::ConditionalBatch,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let app = app.clone();
        let path = path.clone();
        async move { request(app, "PUT", &path, json!({"description":"late"})).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if retention::load(inner.as_ref(), &id)
                .await
                .unwrap()
                .unwrap()
                .value()
                .description
                .as_deref()
                == Some("late")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        request(app, "PUT", &path, json!({"compliance_hold":true}))
            .await
            .0,
        StatusCode::OK
    );
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    assert!(
        retention::load(inner.as_ref(), &id)
            .await
            .unwrap()
            .unwrap()
            .value()
            .compliance_hold
    );
    assert!(
        audit_record(&gateway, audit.as_ref())
            .await
            .expires_at
            .is_none(),
        "late response restored old audit expiry"
    );
}

fn audited_replica(
    store: Arc<dyn StateStore>,
) -> (
    axum::Router,
    Arc<acteon_gateway::Gateway>,
    Arc<acteon_audit_memory::MemoryAuditStore>,
) {
    let audit = Arc::new(acteon_audit_memory::MemoryAuditStore::new());
    let mut state = super::build_test_state_with_audit(vec![], Some(audit.clone()));
    let gateway = Arc::new(
        acteon_gateway::GatewayBuilder::new()
            .state(store)
            .lock(Arc::new(acteon_state_memory::MemoryDistributedLock::new()))
            .audit(audit.clone())
            .audit_ttl_seconds(60)
            .provider(Arc::new(super::MockProvider::new("email")))
            .build()
            .unwrap(),
    );
    state.gateway = gateway.clone();
    state.metrics = gateway.metrics_arc();
    (super::build_app(state), gateway, audit)
}

async fn audit_record(
    gateway: &acteon_gateway::Gateway,
    audit: &dyn acteon_audit::store::AuditStore,
) -> acteon_audit::record::AuditRecord {
    let action = acteon_core::Action::new("default", "default", "email", "send", json!({}));
    let id = action.id.to_string();
    assert!(matches!(
        gateway.dispatch(action, None).await.unwrap(),
        acteon_core::ActionOutcome::Executed(_)
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(record) = audit.get_by_action_id(&id).await.unwrap() {
                return record;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn remote_retention_writes_and_lost_responses_control_real_audit_expiry() {
    use acteon_state::testing::faults::WriteOperation;
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (app, _, _) = audited_replica(store.clone());
    let (_, reader, audit) = audited_replica(inner.clone());
    let (status, record) = request(
        app.clone(),
        "POST",
        "/v1/retention",
        json!({"audit_ttl_seconds":120}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let path = format!("/v1/retention/{}", record["id"].as_str().unwrap());
    let first = audit_record(&reader, audit.as_ref()).await;
    assert_eq!(
        (first.expires_at.unwrap() - first.dispatched_at).num_seconds(),
        120
    );
    store
        .fail_next(
            KeyKind::Retention,
            WriteOperation::ConditionalBatch,
            FaultTiming::After,
        )
        .unwrap();
    assert_eq!(
        request(app.clone(), "PUT", &path, json!({"compliance_hold":true}))
            .await
            .0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(
        audit_record(&reader, audit.as_ref())
            .await
            .expires_at
            .is_none()
    );
    assert_eq!(
        request(app, "DELETE", &path, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    let after = audit_record(&reader, audit.as_ref()).await;
    assert_eq!(
        (after.expires_at.unwrap() - after.dispatched_at).num_seconds(),
        60
    );
}
