//! Reproducible canonical schemas for cross-language HTTP quota models.

use std::collections::{BTreeMap, BTreeSet};

use utoipa::OpenApi;

use super::openapi::ApiDoc;

const ROOTS: &[&str] = &[
    "CreateQuotaRequest",
    "UpdateQuotaRequest",
    "QuotaResponse",
    "QuotaUsageResponse",
    "ListQuotasResponse",
    "ErrorResponse",
];

fn collect_refs(value: &serde_json::Value, refs: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref").and_then(serde_json::Value::as_str)
                && let Some(name) = reference.strip_prefix("#/components/schemas/")
            {
                refs.insert(name.to_owned());
            }
            for value in fields.values() {
                collect_refs(value, refs);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_refs(value, refs);
            }
        }
        _ => {}
    }
}

/// Extract quota API roots and their transitive schema references from the
/// Rust-owned `OpenAPI` document. Domain/persisted authority records are excluded.
pub fn canonical_wire_schema() -> serde_json::Value {
    let document = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
    let all = document["components"]["schemas"]
        .as_object()
        .expect("OpenAPI has component schemas");
    let mut pending: BTreeSet<String> = ROOTS.iter().map(|name| (*name).to_owned()).collect();
    let mut selected = BTreeMap::new();
    while let Some(name) = pending.pop_first() {
        if selected.contains_key(&name) {
            continue;
        }
        let schema = all
            .get(&name)
            .unwrap_or_else(|| panic!("missing canonical schema {name}"))
            .clone();
        let mut references = BTreeSet::new();
        collect_refs(&schema, &mut references);
        pending.extend(references);
        selected.insert(name, schema);
    }
    serde_json::json!({
        "source": "acteon-server OpenAPI component schemas",
        "roots": ROOTS,
        "schemas": selected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_quota_schema_matches_rust_dtos() {
        let checked: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../clients/contract-fixtures/quota-schema.json"
        ))
        .unwrap();
        assert_eq!(canonical_wire_schema(), checked);
        let encoded = serde_json::to_string(&checked).unwrap();
        assert!(!encoded.contains("history_retention"));
        assert!(!encoded.contains("CallerIdentity"));
    }

    #[test]
    fn openapi_denominator_excludes_internal_authority() {
        let document = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
        let schemas = document["components"]["schemas"]
            .as_object()
            .expect("OpenAPI has component schemas");
        assert!(
            schemas.len() >= 200,
            "expected complete OpenAPI DTO denominator (>=200 schemas), got {}",
            schemas.len()
        );
        let paths = document["paths"].as_object().expect("OpenAPI has paths");
        assert!(
            paths.len() >= 150,
            "expected OpenAPI path denominator (>=150 paths), got {}",
            paths.len()
        );
        let encoded = serde_json::to_string(schemas).unwrap();
        for forbidden in [
            "history_retention",
            "CallerIdentity",
            "ApprovalKey",
            "permit_secret",
        ] {
            assert!(
                !encoded.contains(forbidden),
                "internal authority `{forbidden}` leaked into OpenAPI component schemas"
            );
        }
    }
}
