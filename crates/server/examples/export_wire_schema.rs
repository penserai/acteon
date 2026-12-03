//! Emit the canonical public HTTP component schemas for SDK generation.

fn main() {
    let schemas = acteon_server::api::wire_schema::canonical_wire_schema();
    println!(
        "{}",
        serde_json::to_string_pretty(&schemas).expect("component schemas serialize")
    );
}
