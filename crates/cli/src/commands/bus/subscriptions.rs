use std::collections::HashMap;

use acteon_ops::OpsClient;
use acteon_ops::acteon_client::{
    AckOffset, BusConsumeItem, BusSubscriptionFilter, ConsumeBusTopic, CreateSubscription,
};
use clap::{Args, Subcommand};
use futures::StreamExt;
use tracing::{info, warn};

use crate::OutputFormat;
use crate::commands::bus::parse_kv;

#[derive(Args, Debug)]
pub struct SubscriptionsArgs {
    #[command(subcommand)]
    pub command: SubscriptionsCommand,
}

#[derive(Subcommand, Debug)]
pub enum SubscriptionsCommand {
    /// List subscriptions, optionally filtered.
    List {
        #[arg(long)]
        topic: Option<String>,
    },
    /// Create a durable subscription (Kafka consumer group).
    Create {
        /// Subscription id (unique within `(namespace, tenant)`).
        #[arg(long)]
        id: String,
        /// Topic Kafka name to consume.
        #[arg(long)]
        topic: String,
        /// `earliest` or `latest`.
        #[arg(long)]
        starting_offset: Option<String>,
        /// `auto` or `manual`.
        #[arg(long)]
        ack_mode: Option<String>,
        /// Require live HTTP receipt acknowledgements (manual mode).
        #[arg(long)]
        receipt_required: bool,
        /// Optional dead-letter topic Kafka name.
        #[arg(long)]
        dead_letter_topic: Option<String>,
        #[arg(long)]
        ack_timeout_ms: Option<u64>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long = "label", value_parser = parse_kv)]
        labels: Vec<(String, String)>,
    },
    /// Delete a subscription by `(namespace, tenant, id)`.
    Delete {
        #[arg(long)]
        id: String,
    },
    /// Report per-partition lag for a subscription's group.
    Lag {
        #[arg(long)]
        id: String,
    },
    /// Commit an offset on behalf of the subscription's group.
    /// **Performance warning**: full broker round-trip per call —
    /// suitable for end-of-batch checkpoints, not per-record acks.
    Ack {
        #[arg(long)]
        id: String,
        #[arg(long)]
        partition: i32,
        #[arg(long)]
        offset: i64,
    },
    /// Consume a subscription via SSE. Prints each record as JSONL on
    /// stdout (one JSON object per line). Stops on Ctrl-C or after
    /// `--limit` records.
    Consume {
        /// Subscription id (Kafka consumer group).
        #[arg(long)]
        id: String,
        /// Full Kafka topic name (`namespace.tenant.name`).
        #[arg(long)]
        topic: String,
        /// `earliest` or `latest` (default: server default).
        #[arg(long)]
        from: Option<String>,
        /// Stop after this many records. Defaults to unbounded.
        #[arg(long)]
        limit: Option<usize>,
    },
}

async fn run_list(
    ops: &OpsClient,
    topic: Option<&str>,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let filter = BusSubscriptionFilter {
        topic: topic.map(str::to_owned),
    };
    let resp = ops.client().list_bus_subscriptions(&filter).await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&resp)?),
        OutputFormat::Text => {
            info!(count = resp.count, "Bus subscriptions");
            for s in &resp.subscriptions {
                info!(
                    id = %s.id,
                    topic = %s.topic,
                    namespace = %s.namespace,
                    tenant = %s.tenant,
                    starting_offset = %s.starting_offset,
                    ack_mode = %s.ack_mode,
                    "Subscription"
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_create(
    ops: &OpsClient,
    id: &str,
    topic: &str,
    starting_offset: Option<&str>,
    ack_mode: Option<&str>,
    receipt_required: bool,
    dead_letter_topic: Option<&str>,
    ack_timeout_ms: Option<u64>,
    description: Option<&str>,
    labels: &[(String, String)],
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let req = CreateSubscription {
        id: id.to_owned(),
        topic: topic.to_owned(),
        starting_offset: starting_offset.map(str::to_owned),
        ack_mode: ack_mode.map(str::to_owned),
        receipt_required,
        dead_letter_topic: dead_letter_topic.map(str::to_owned),
        ack_timeout_ms,
        description: description.map(str::to_owned),
        labels: labels.iter().cloned().collect::<HashMap<_, _>>(),
    };
    let sub = ops.client().create_bus_subscription(&req).await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&sub)?),
        OutputFormat::Text => info!(
            id = %sub.id,
            topic = %sub.topic,
            "Subscription created"
        ),
    }
    Ok(())
}

async fn run_lag(ops: &OpsClient, id: &str, format: &OutputFormat) -> anyhow::Result<()> {
    let lag = ops.client().get_bus_lag(id).await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&lag)?),
        OutputFormat::Text => {
            info!(
                id = %lag.subscription_id,
                topic = %lag.topic,
                total_lag = lag.total_lag,
                "Subscription lag"
            );
            for p in &lag.partitions {
                info!(
                    partition = p.partition,
                    committed = p.committed,
                    high_water = p.high_water_mark,
                    lag = p.lag,
                    "Partition"
                );
            }
        }
    }
    Ok(())
}

async fn run_consume(
    ops: &OpsClient,
    id: &str,
    topic: &str,
    from: Option<&str>,
    limit: Option<usize>,
) -> anyhow::Result<()> {
    let params = ConsumeBusTopic {
        topic: topic.to_owned(),
        from: from.map(str::to_owned),
        reconnect: None,
    };
    let mut stream = ops.client().consume_bus_subscription(id, &params).await?;
    let mut count = 0usize;
    while let Some(item) = stream.next().await {
        match item? {
            BusConsumeItem::Message(msg) => {
                println!("{}", serde_json::to_string(&msg)?);
                count += 1;
                if let Some(max) = limit
                    && count >= max
                {
                    break;
                }
            }
            BusConsumeItem::Error { message } => {
                warn!(error = %message, "bus.error");
            }
            BusConsumeItem::KeepAlive => {}
            BusConsumeItem::Reconnected {
                backoff_ms,
                attempt,
            } => {
                warn!(
                    backoff_ms,
                    attempt, "bus subscription reconnected (best-effort tail; gaps possible)"
                );
            }
            other => {
                warn!(?other, "unhandled bus consume item — bump the SDK?");
            }
        }
    }
    Ok(())
}

pub async fn run(
    ops: &OpsClient,
    args: &SubscriptionsArgs,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    match &args.command {
        SubscriptionsCommand::List { topic } => {
            run_list(ops, topic.as_deref(), format).await?;
        }
        SubscriptionsCommand::Create {
            id,
            topic,
            starting_offset,
            ack_mode,
            receipt_required,
            dead_letter_topic,
            ack_timeout_ms,
            description,
            labels,
        } => {
            run_create(
                ops,
                id,
                topic,
                starting_offset.as_deref(),
                ack_mode.as_deref(),
                *receipt_required,
                dead_letter_topic.as_deref(),
                *ack_timeout_ms,
                description.as_deref(),
                labels,
                format,
            )
            .await?;
        }
        SubscriptionsCommand::Delete { id } => {
            ops.client().delete_bus_subscription(id).await?;
            info!(id = %id, "Subscription deleted");
        }
        SubscriptionsCommand::Lag { id } => {
            run_lag(ops, id, format).await?;
        }
        SubscriptionsCommand::Ack {
            id,
            partition,
            offset,
        } => {
            ops.client()
                .ack_bus_subscription(
                    id,
                    AckOffset {
                        partition: *partition,
                        offset: *offset,
                    },
                )
                .await?;
            info!(
                id = %id,
                partition = *partition,
                offset = *offset,
                "Offset committed"
            );
        }
        SubscriptionsCommand::Consume {
            id,
            topic,
            from,
            limit,
        } => {
            let _ = format;
            run_consume(ops, id, topic, from.as_deref(), *limit).await?;
        }
    }
    Ok(())
}
