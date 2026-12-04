use acteon_ops::OpsClient;
use acteon_ops::acteon_client::EventQuery;
use clap::{Args, Subcommand};
use tracing::info;

use crate::OutputFormat;

#[derive(Args, Debug)]
pub struct EventsArgs {
    #[command(subcommand)]
    pub command: EventsCommand,
}

#[derive(Subcommand, Debug)]
pub enum EventsCommand {
    /// List stateful events.
    List {
        /// Filter by state.
        #[arg(long)]
        status: Option<String>,
        /// Maximum results per page (1..=100).
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Continue an empty or partial page, preserving status and limit.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Transition an event to a new state.
    Transition {
        /// Event fingerprint.
        fingerprint: String,
        /// Target state (e.g. "acknowledged", "resolved").
        #[arg(long)]
        to: String,
    },
}

pub async fn run(ops: &OpsClient, args: &EventsArgs, format: &OutputFormat) -> anyhow::Result<()> {
    match &args.command {
        EventsCommand::List {
            status,
            limit,
            cursor,
        } => {
            let query = EventQuery {
                status: status.clone(),
                limit: Some(*limit),
                cursor: cursor.clone(),
            };
            let resp = ops.client().list_events(&query).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(
                        count = resp.count,
                        examined = resp.examined,
                        index_migration = resp.index_migration,
                        "Events page"
                    );
                    if let Some(cursor) = &resp.next_cursor {
                        info!(cursor = %cursor, "Continue with --cursor, preserving --status and --limit");
                    }
                    for event in &resp.events {
                        let updated = event.updated_at.as_deref().unwrap_or("?");
                        info!(
                            fingerprint = %event.fingerprint,
                            state = %event.state,
                            updated = %updated,
                            "Event"
                        );
                    }
                }
            }
        }
        EventsCommand::Transition { fingerprint, to } => {
            let resp = ops.client().transition_event(fingerprint, to).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(
                        fingerprint = %resp.fingerprint,
                        previous_state = %resp.previous_state,
                        new_state = %resp.new_state,
                        notify = resp.notify,
                        "Event transitioned"
                    );
                }
            }
        }
    }
    Ok(())
}
