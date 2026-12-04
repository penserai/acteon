use super::template_consistency::{replica, request};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::MemoryStateStore;
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;

fn fixture(family: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/template-pagination.json"
    ))
    .unwrap();
    all[family].clone()
}

fn path(family: &str, query: &str, cursor: Option<&str>) -> String {
    let mut pairs = url::form_urlencoded::Serializer::new(query.to_owned());
    if let Some(cursor) = cursor {
        pairs.append_pair("cursor", cursor);
    }
    let suffix = if family == "profiles" {
        "/profiles"
    } else {
        ""
    };
    format!("/v1/templates{suffix}?{}", pairs.finish())
}

async fn collect(app: Router, family: &str, query: &str) -> Vec<Value> {
    let mut cursor = None;
    let mut rows = Vec::new();
    for attempt in 0..100 {
        let (status, page) = request(
            app.clone(),
            "GET",
            &path(family, query, cursor.as_deref()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let batch = page[family].as_array().unwrap();
        assert_eq!(page["count"], batch.len());
        assert!(page["examined"].as_u64().unwrap() <= 3);
        assert!(batch.len() <= 2);
        rows.extend(batch.iter().cloned());
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return rows;
        }
        assert!(attempt < 99, "discovery must finish, including empty pages");
    }
    unreachable!()
}

async fn seed(store: &dyn StateStore, family: &str, kind: KeyKind, n: usize, tenant: &str) {
    let mut row = fixture(family)["page"][family][0].clone();
    row["id"] = json!(format!("{family}-{n:03}"));
    row["name"] = row["id"].clone();
    row["tenant"] = json!(tenant);
    store
        .set(
            &StateKey::new("_system", "_templates", kind, row["id"].as_str().unwrap()),
            &row.to_string(),
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn template_pages_bound_legacy_discovery_and_preserve_offset() {
    use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
    for (family, kind) in [
        ("templates", KeyKind::Template),
        ("profiles", KeyKind::TemplateProfile),
    ] {
        let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        for n in 0..40 {
            seed(store.as_ref(), family, kind.clone(), n, "default").await;
        }
        seed(store.as_ref(), family, kind.clone(), 40, "foreign").await;
        store
            .fail_next_read(kind, ReadOperation::ScanByKind, FaultTiming::Before)
            .unwrap();
        let (app, _) = replica(store.clone());
        let all = collect(app.clone(), family, "limit=2").await;
        assert_eq!(all.len(), 40);
        assert!(all.iter().all(|row| row["tenant"] == "default"));
        let offset = collect(app, family, "limit=2&offset=7").await;
        assert_eq!(offset, all[7..]);
        assert_eq!(store.consumed(), 0, "no unbounded global scan");
    }
}

#[tokio::test]
async fn template_cursors_bind_catalog_kind_and_query() {
    let store = Arc::new(MemoryStateStore::new());
    let (app, _) = replica(store);
    for family in ["templates", "profiles"] {
        let (_, first) = request(
            app.clone(),
            "GET",
            &path(family, "limit=2", None),
            Value::Null,
        )
        .await;
        let cursor = first["next_cursor"].as_str().unwrap();
        for query in ["limit=1", "limit=2&offset=1", "limit=2&tenant=foreign"] {
            assert_eq!(
                request(
                    app.clone(),
                    "GET",
                    &path(family, query, Some(cursor)),
                    Value::Null
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        let other = if family == "templates" {
            "profiles"
        } else {
            "templates"
        };
        assert_eq!(
            request(
                app.clone(),
                "GET",
                &path(other, "limit=2", Some(cursor)),
                Value::Null
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        for query in ["limit=0", "limit=101", "cursor=invalid"] {
            assert_eq!(
                request(app.clone(), "GET", &path(family, query, None), Value::Null)
                    .await
                    .0,
                StatusCode::BAD_REQUEST
            );
        }
    }
}

#[tokio::test]
async fn template_pages_match_shared_wire_fixture() {
    for (family, kind) in [
        ("templates", KeyKind::Template),
        ("profiles", KeyKind::TemplateProfile),
    ] {
        let store = Arc::new(MemoryStateStore::new());
        let expected = fixture(family)["page"].clone();
        let row = &expected[family][0];
        store
            .set(
                &StateKey::new(
                    "_system",
                    "_templates",
                    kind.clone(),
                    row["id"].as_str().unwrap(),
                ),
                &row.to_string(),
                None,
            )
            .await
            .unwrap();
        let (app, _) = replica(store.clone());
        let mut cursor = None;
        for attempt in 0..10 {
            let (status, page) = request(
                app.clone(),
                "GET",
                &path(family, "", cursor.as_deref()),
                Value::Null,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                assert_eq!(page, expected);
                break;
            }
            assert_eq!(page["count"], 0, "migration is an empty continuation");
            assert!(page["index_migration"].as_bool().unwrap());
            assert!(attempt < 9);
        }
        let mut later = row.clone();
        later["id"] = json!("z-later");
        later["name"] = json!("z-later");
        let later_key = StateKey::new("_system", "_templates", kind.clone(), "z-later");
        let raw = later.to_string();
        assert!(
            acteon_state::catalog_index::commit(
                store.as_ref(),
                &[acteon_state::ConditionalMutation {
                    key: &later_key,
                    condition: acteon_state::BatchCondition::Absent,
                    change: acteon_state::BatchChange::Put(&raw),
                }]
            )
            .await
            .unwrap()
        );
        let (_, first) = request(
            app.clone(),
            "GET",
            &path(family, "limit=1", None),
            Value::Null,
        )
        .await;
        assert_eq!(first[family][0]["id"], row["id"]);
        store
            .delete(&StateKey::new(
                "_system",
                "_templates",
                kind,
                row["id"].as_str().unwrap(),
            ))
            .await
            .unwrap();
        let (status, next) = request(
            app,
            "GET",
            &path(family, "limit=1", first["next_cursor"].as_str()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(next[family][0]["id"], "z-later");
        assert!(next["examined"].as_u64().unwrap() <= 2);
    }
}
