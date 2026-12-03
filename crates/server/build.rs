use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;

fn quoted(value: &str) -> String {
    serde_json::to_string(value).expect("route manifest strings serialize")
}

// This is a deliberately linear manifest compiler: validation, route grouping,
// and emission stay adjacent so a newly added field cannot be accepted without
// also being represented in the generated router and metadata table.
#[allow(clippy::too_many_lines)]
fn main() {
    let manifest_path = "src/api/routes.json";
    println!("cargo:rerun-if-changed={manifest_path}");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(manifest_path).expect("route manifest must be readable"),
    )
    .expect("route manifest must be valid JSON");
    let routes = manifest["routes"]
        .as_array()
        .expect("route manifest requires a routes array");
    let mut names = HashSet::new();
    let mut operations = HashSet::new();
    let mut groups: Vec<(String, String, Vec<&serde_json::Value>)> = Vec::new();
    let mut group_index: HashMap<(String, String), usize> = HashMap::new();
    for route in routes {
        let name = route["name"].as_str().expect("route name");
        let method = route["method"].as_str().expect("route method");
        let path = route["path"].as_str().expect("route path");
        let visibility = route["visibility"].as_str().expect("route visibility");
        let permission = route["permission"].as_str();
        assert!(names.insert(name), "duplicate route name: {name}");
        assert!(
            operations.insert((method, path)),
            "duplicate route operation: {method} {path}"
        );
        assert!(
            matches!(method, "GET" | "POST" | "PUT" | "DELETE" | "PATCH"),
            "unsupported route method: {method}"
        );
        assert!(
            matches!(visibility, "public" | "protected"),
            "invalid route visibility: {visibility}"
        );
        assert_eq!(
            permission.is_none(),
            visibility == "public",
            "only public routes may omit a permission: {name}"
        );
        assert!(
            route["body_limit"].is_null() || route["body_limit"].as_str() == Some("a2a"),
            "invalid body limit profile: {name}"
        );
        let key = (visibility.to_owned(), path.to_owned());
        let index = *group_index.entry(key.clone()).or_insert_with(|| {
            groups.push((key.0, key.1, Vec::new()));
            groups.len() - 1
        });
        groups[index].2.push(route);
    }

    let mut generated = String::new();
    for visibility in ["public", "protected"] {
        writeln!(generated, "#[allow(clippy::too_many_lines)]").unwrap();
        writeln!(
            generated,
            "pub(crate) fn {visibility}_router() -> axum::Router<super::AppState> {{"
        )
        .unwrap();
        writeln!(generated, "    let mut router = axum::Router::new();").unwrap();
        for (group_visibility, path, methods) in &groups {
            if group_visibility != visibility {
                continue;
            }
            let first = methods[0];
            let method = first["method"].as_str().unwrap().to_ascii_lowercase();
            let handler = first["handler"].as_str().unwrap();
            write!(
                generated,
                "    let methods = axum::routing::{method}(super::{handler})"
            )
            .unwrap();
            for route in &methods[1..] {
                let method = route["method"].as_str().unwrap().to_ascii_lowercase();
                let handler = route["handler"].as_str().unwrap();
                write!(generated, ".{method}(super::{handler})").unwrap();
            }
            if methods
                .iter()
                .any(|route| route["body_limit"].as_str() == Some("a2a"))
            {
                write!(
                    generated,
                    ".layer(axum::extract::DefaultBodyLimit::max(super::a2a::A2A_MAX_BODY_BYTES))"
                )
                .unwrap();
            }
            writeln!(generated, ";").unwrap();
            writeln!(
                generated,
                "    router = router.route({}, methods);",
                quoted(path)
            )
            .unwrap();
        }
        writeln!(generated, "    router\n}}\n").unwrap();
    }
    writeln!(generated, "pub static ROUTES: &[RouteDeclaration] = &[").unwrap();
    for route in routes {
        let permission = route["permission"].as_str().map_or_else(
            || "None".to_owned(),
            |permission| format!("Some(Permission::{permission})"),
        );
        let response = match route["response"].as_str().expect("response kind") {
            "json" => "Json",
            "text" => "Text",
            "stream" => "Stream",
            other => panic!("invalid response kind: {other}"),
        };
        let body_limit = if route["body_limit"].as_str() == Some("a2a") {
            "A2a"
        } else {
            "Default"
        };
        writeln!(
            generated,
            "    RouteDeclaration {{ name: {}, method: {}, path: {}, permission: {permission}, public: {}, response: ResponseKind::{response}, body_limit: BodyLimit::{body_limit} }},",
            quoted(route["name"].as_str().unwrap()),
            quoted(route["method"].as_str().unwrap()),
            quoted(route["path"].as_str().unwrap()),
            route["visibility"].as_str().unwrap() == "public",
        )
        .unwrap();
    }
    writeln!(generated, "];").unwrap();
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set"))
        .join("routes_generated.rs");
    std::fs::write(output, generated).expect("generated route module must be writable");
}
