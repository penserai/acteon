use super::{build_app, build_test_state};
use std::sync::Arc;

use acteon_gateway::{Gateway, GatewayBuilder};
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
use acteon_state::{KeyKind, StateStore};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

pub(super) fn replica(store: Arc<dyn StateStore>) -> (Router, Arc<Gateway>) {
    let mut state = build_test_state(vec![]);
    let gateway = Arc::new(
        GatewayBuilder::new()
            .state(store)
            .lock(Arc::new(MemoryDistributedLock::new()))
            .build()
            .unwrap(),
    );
    state.gateway = gateway.clone();
    state.metrics = gateway.metrics_arc();
    (build_app(state), gateway)
}

pub(super) async fn request(
    app: Router,
    method: &str,
    path: &str,
    value: Value,
) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        },
    )
}

async fn create(app: Router) -> String {
    let (status, body) = request(
        app,
        "POST",
        "/v1/templates",
        json!({"name":"message","content":"Hello {{ name }}"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"].as_str().unwrap().into()
}

#[tokio::test]
async fn replicas_validate_durable_references_and_refresh_complete_catalogs() {
    let store = Arc::new(MemoryStateStore::new());
    let (first, first_gateway) = replica(store.clone());
    let (second, second_gateway) = replica(store);
    let id = create(first.clone()).await;
    assert!(!second_gateway.template_exists("default", "default", "message"));
    let (status, profile) = request(
        second.clone(),
        "POST",
        "/v1/templates/profiles",
        json!({"name":"email", "fields":{"body":{"$ref":"message"}}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    assert!(
        first_gateway
            .template_profiles_for_scope("default", "default")
            .is_empty()
    );
    let path = format!("/v1/templates/{id}");
    assert_eq!(
        request(first.clone(), "DELETE", &path, Value::Null).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            second.clone(),
            "PUT",
            &path,
            json!({"content":"Updated {{ name }}"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, rendered) = request(
        second.clone(),
        "POST",
        "/v1/templates/render",
        json!({"profile":"email", "payload":{"name":"Ada"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rendered}");
    assert_eq!(rendered["rendered"]["body"], "Updated Ada");
    let profile_path = format!("/v1/templates/profiles/{}", profile["id"].as_str().unwrap());
    assert_eq!(
        request(second, "DELETE", &profile_path, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(first, "DELETE", &path, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn overlapping_creates_return_conflict_without_an_orphan() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (first, _) = replica(store.clone());
    let (second, _) = replica(inner.clone());
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Template,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn(async move {
        request(
            first,
            "POST",
            "/v1/templates",
            json!({"name":"message", "content":"first"}),
        )
        .await
    });
    reached.await.unwrap();
    let winner = create(second).await;
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap().0, StatusCode::CONFLICT);
    let rows = inner
        .scan_keys("_system", "_templates", KeyKind::Template, None)
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .filter(|(_, raw)| serde_json::from_str::<acteon_core::Template>(raw).is_ok())
            .count(),
        1
    );
    assert_eq!(
        inner
            .get(&acteon_state::templates::name_key::<acteon_core::Template>(
                "default", "default", "message"
            ))
            .await
            .unwrap()
            .as_deref(),
        Some(winner.as_str())
    );
}

#[tokio::test]
async fn concurrent_updates_reapply_patches_without_losing_independent_fields() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (first, _) = replica(store.clone());
    let (second, _) = replica(inner);
    let id = create(first.clone()).await;
    let path = format!("/v1/templates/{id}");
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Template,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let path = path.clone();
        async move { request(first, "PUT", &path, json!({"content":"changed"})).await }
    });
    reached.await.unwrap();
    assert_eq!(
        request(
            second.clone(),
            "PUT",
            &path,
            json!({"description":"independent"})
        )
        .await
        .0,
        StatusCode::OK
    );
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    let (status, record) = request(second, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(record["content"], "changed");
    assert_eq!(record["description"], "independent");
}

#[tokio::test]
async fn delayed_post_commit_refresh_cannot_replace_a_newer_catalog() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let (app, gateway) = replica(store.clone());
    let id = create(app.clone()).await;
    let path = format!("/v1/templates/{id}");
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Template,
            ReadOperation::ScanByKindBounded,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let app = app.clone();
        let path = path.clone();
        async move { request(app, "PUT", &path, json!({"content":"older"})).await }
    });
    reached.await.unwrap();
    assert_eq!(
        request(app, "PUT", &path, json!({"content":"newer"}))
            .await
            .0,
        StatusCode::OK
    );
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    assert_eq!(
        gateway.templates().values().next().unwrap().content,
        "newer"
    );
}

#[tokio::test]
async fn syntax_validation_does_not_execute_templates_or_hide_unknown_statements() {
    let (app, _) = replica(Arc::new(MemoryStateStore::new()));
    let invalid = "{% fro item in items %}x{% endfor %}";
    assert_eq!(
        request(
            app.clone(),
            "POST",
            "/v1/templates",
            json!({"name":"bad", "content":invalid})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            app.clone(),
            "POST",
            "/v1/templates/profiles",
            json!({"name":"bad", "fields":{"body":invalid}})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            app.clone(),
            "POST",
            "/v1/templates",
            json!({"name":"source", "content":"hi", "labels":{"_source":"toml"}})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let valid = "{% for item in range(1000000000) %}{{ unknown }}{% endfor %}";
    let (status, body) = request(
        app,
        "POST",
        "/v1/templates",
        json!({"name":"syntax-only", "content":valid}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
