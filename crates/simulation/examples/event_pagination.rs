//! Read bounded event pages from a running server, including empty pages.
//! Run: `cargo run -p acteon-simulation --example event_pagination`
//! Configure `ACTEON_URL`, optional `ACTEON_API_KEY`, and optional
//! `ACTEON_EVENT_CURSOR` to resume this example's fixed query.

use acteon_client::{ActeonClient, EventQuery};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = ActeonClient::builder(
        std::env::var("ACTEON_URL").unwrap_or_else(|_| "http://localhost:8080".into()),
    );
    if let Ok(key) = std::env::var("ACTEON_API_KEY") {
        builder = builder.api_key(key);
    }
    let client = builder.build()?;
    let mut query = EventQuery {
        status: std::env::var("ACTEON_EVENT_STATUS").ok(),
        limit: Some(25),
        cursor: std::env::var("ACTEON_EVENT_CURSOR").ok(),
    };
    // The consumer also limits its total work; the server limits each request.
    for _ in 0..100 {
        let page = client.list_events(&query).await?;
        println!(
            "Page: {} events, {} candidates, migration={}",
            page.count, page.examined, page.index_migration
        );
        for event in page.events {
            println!("{}: {}", event.fingerprint, event.state);
        }
        query.cursor = page.next_cursor;
        if query.cursor.is_none() {
            println!("Traversal complete. Restart to discover inserts before the cursor.");
            return Ok(());
        }
    }
    eprintln!(
        "Traversal incomplete; resume with ACTEON_EVENT_CURSOR={:?}",
        query.cursor.unwrap()
    );
    Err("example reached its 100-page budget".into())
}
