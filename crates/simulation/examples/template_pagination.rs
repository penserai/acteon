//! Discover templates or profiles through bounded HTTP pages.
//! Run: `cargo run -p acteon-simulation --example template_pagination`
//! Configure `ACTEON_URL`, optional `ACTEON_API_KEY`, `ACTEON_TEMPLATE_KIND`
//! (`templates` or `profiles`) and optional `ACTEON_TEMPLATE_CURSOR` to resume.

use acteon_client::{ActeonClient, TemplateQuery};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = ActeonClient::builder(
        std::env::var("ACTEON_URL").unwrap_or_else(|_| "http://localhost:8080".into()),
    );
    if let Ok(key) = std::env::var("ACTEON_API_KEY") {
        builder = builder.api_key(key);
    }
    let client = builder.build()?;
    let kind = std::env::var("ACTEON_TEMPLATE_KIND").unwrap_or_else(|_| "templates".into());
    if kind != "templates" && kind != "profiles" {
        return Err("ACTEON_TEMPLATE_KIND must be templates or profiles".into());
    }
    let mut query = TemplateQuery {
        limit: Some(25),
        offset: Some(0),
        cursor: std::env::var("ACTEON_TEMPLATE_CURSOR").ok(),
    };
    // Bound the consumer as well as each server request. An empty page is not
    // completion while the server is migrating legacy records or skipping rows.
    for _ in 0..100 {
        let page = if kind == "templates" {
            serde_json::to_value(client.list_templates_page(&query).await?)?
        } else {
            serde_json::to_value(client.list_profiles_page(&query).await?)?
        };
        println!("{}", serde_json::to_string_pretty(&page)?);
        query.cursor = page["next_cursor"].as_str().map(str::to_owned);
        if query.cursor.is_none() {
            return Ok(());
        }
    }
    eprintln!(
        "Traversal incomplete; resume with ACTEON_TEMPLATE_CURSOR={:?}",
        query.cursor.unwrap()
    );
    Err("example reached its 100-page budget".into())
}
