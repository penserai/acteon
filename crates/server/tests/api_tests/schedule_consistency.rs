use super::template_consistency::{replica, request};
use acteon_state::{
    KeyKind,
    testing::faults::{FaultStore, FaultTiming, ReadOperation},
};
use acteon_state_memory::MemoryStateStore;
use axum::{Router, http::StatusCode};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use std::sync::Arc;

async fn create(app: Router, silence: bool) -> (String, Value) {
    let (path, body) = if silence {
        (
            "/v1/silences",
            json!({"matchers":[{"name":"severity","value":"critical","op":"equal"}], "duration_seconds":3600, "comment":"original"}),
        )
    } else {
        (
            "/v1/time-intervals",
            json!({"name":"window", "time_ranges":[], "description":"original"}),
        )
    };
    let (status, value) = request(app, "POST", path, body).await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    (
        if silence {
            format!("/v1/silences/{}", value["id"].as_str().unwrap())
        } else {
            "/v1/time-intervals/window".into()
        },
        value,
    )
}

#[tokio::test]
async fn concurrent_interval_creation_returns_conflict_and_preserves_the_winner() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let (app, _) = replica(store.clone());
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::TimeInterval,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn(request(
        app.clone(),
        "POST",
        "/v1/time-intervals",
        json!({"name":"window", "description":"late"}),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), reached)
        .await
        .unwrap()
        .unwrap();
    let (status, _) = request(
        app.clone(),
        "POST",
        "/v1/time-intervals",
        json!({"name":"window", "description":"winner"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap().0, StatusCode::CONFLICT);
    let (status, current) = request(app, "GET", "/v1/time-intervals/window", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current["description"], "winner");
}

#[tokio::test]
async fn concurrent_schedule_updates_reapply_fields_to_the_latest_authorized_record() {
    for silence in [false, true] {
        let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        let (app, _) = replica(store.clone());
        let (path, _) = create(app.clone(), silence).await;
        let kind = if silence {
            KeyKind::Silence
        } else {
            KeyKind::TimeInterval
        };
        let (reached, resume) = store
            .pause_next_read(kind, ReadOperation::GetVersioned, FaultTiming::After)
            .unwrap();
        let field = if silence { "comment" } else { "description" };
        let pending = tokio::spawn({
            let app = app.clone();
            let path = path.clone();
            async move { request(app, "PUT", &path, json!({field:"first patch"})).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        let end = Utc::now() + Duration::hours(5);
        let patch = if silence {
            json!({"ends_at":end})
        } else {
            json!({"location":"Europe/Paris"})
        };
        let (status, value) = request(app.clone(), "PUT", &path, patch).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        resume.send(()).unwrap();
        assert_eq!(pending.await.unwrap().0, StatusCode::OK);
        let (status, value) = request(app, "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value[field], "first patch");
        if silence {
            assert_eq!(value["ends_at"], json!(end));
        } else {
            assert_eq!(value["location"], "Europe/Paris");
        }
    }
}

#[tokio::test]
async fn delayed_post_commit_schedule_refresh_cannot_restore_older_configuration() {
    for silence in [false, true] {
        let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        let (app, gateway) = replica(store.clone());
        let (path, _) = create(app.clone(), silence).await;
        let kind = if silence {
            KeyKind::Silence
        } else {
            KeyKind::TimeInterval
        };
        let (reached, resume) = store
            .pause_next_read(kind, ReadOperation::ScanByKindBounded, FaultTiming::After)
            .unwrap();
        let field = if silence { "comment" } else { "description" };
        let pending = tokio::spawn({
            let app = app.clone();
            let path = path.clone();
            async move { request(app, "PUT", &path, json!({field:"older"})).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            request(app.clone(), "PUT", &path, json!({field:"newer"}))
                .await
                .0,
            StatusCode::OK
        );
        resume.send(()).unwrap();
        assert_eq!(pending.await.unwrap().0, StatusCode::OK);
        let cached = if silence {
            gateway.list_silences(Some("default"), Some("default"))[0]
                .comment
                .clone()
        } else {
            gateway.list_time_intervals(Some("default"), Some("default"))[0]
                .description
                .clone()
                .unwrap()
        };
        assert_eq!(cached, "newer");
        assert_eq!(
            request(app, "GET", &path, Value::Null).await.1[field],
            "newer"
        );
    }
}

#[tokio::test]
async fn future_silence_expiration_keeps_its_original_identity_and_start() {
    let (app, gateway) = replica(Arc::new(MemoryStateStore::new()));
    let start = Utc::now() + Duration::hours(1);
    let (status, original) = request(
        app.clone(),
        "POST",
        "/v1/silences",
        json!({
            "matchers":[{"name":"severity","value":"critical","op":"equal"}],
            "starts_at":start, "duration_seconds":3600, "comment":"planned maintenance"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{original}");
    let path = format!("/v1/silences/{}", original["id"].as_str().unwrap());
    for _ in 0..2 {
        assert_eq!(
            request(app.clone(), "DELETE", &path, Value::Null).await.0,
            StatusCode::NO_CONTENT
        );
        let (status, expired) = request(app.clone(), "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        for field in [
            "id",
            "namespace",
            "tenant",
            "created_by",
            "created_at",
            "starts_at",
            "comment",
        ] {
            assert_eq!(expired[field], original[field]);
        }
        let cached = gateway.list_silences(Some("default"), Some("default"));
        assert_eq!(cached.len(), 1);
        assert!(!cached[0].is_active_at(start));
    }
}
