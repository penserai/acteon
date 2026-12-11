use std::collections::HashMap;

use acteon_ops::OpsClient;
use acteon_ops::acteon_client::{
    AppendBusConversationMessage, BusConversationFilter, BusConversationTransition,
    RegisterBusConversation, ReplayBusConversationParams, UpdateBusConversation,
};
use clap::{Args, Subcommand};
use tracing::info;

use crate::OutputFormat;
use crate::commands::bus::{parse_json_arg, parse_kv};

#[derive(Args, Debug)]
pub struct ConversationsArgs {
    #[command(subcommand)]
    pub command: ConversationsCommand,
}

#[derive(Subcommand, Debug)]
pub enum ConversationsCommand {
    /// List conversations, optionally filtered.
    List {
        /// `active`, `resolved`, or `archived`.
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        participant: Option<String>,
    },
    /// Fetch a single conversation.
    Get {
        #[arg(long)]
        conversation_id: String,
    },
    /// Register a conversation. First in a tenant auto-creates the
    /// shared events topic.
    Create {
        #[arg(long)]
        conversation_id: String,
        #[arg(long)]
        title: Option<String>,
        /// Repeat for multiple participants.
        #[arg(long = "participant")]
        participants: Vec<String>,
        #[arg(long)]
        events_topic: Option<String>,
        #[arg(long = "label", value_parser = parse_kv)]
        labels: Vec<(String, String)>,
    },
    /// Update mutable fields. Use `transition` for state changes.
    Update {
        #[arg(long)]
        conversation_id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long = "participant")]
        participants: Option<Vec<String>>,
        #[arg(long = "label", value_parser = parse_kv)]
        labels: Option<Vec<(String, String)>>,
    },
    /// Delete a conversation. Shared events topic is preserved.
    Delete {
        #[arg(long)]
        conversation_id: String,
    },
    /// Drive the conversation through its state machine.
    Transition {
        #[arg(long)]
        conversation_id: String,
        /// `resolve`, `reopen`, or `archive`.
        #[arg(long)]
        transition: TransitionKind,
    },
    /// Append a message to the conversation thread (per-thread FIFO).
    Append {
        #[arg(long)]
        conversation_id: String,
        /// JSON payload, or `@path/to/file.json`.
        #[arg(long)]
        payload: String,
        #[arg(long)]
        sender: Option<String>,
        #[arg(long = "header", value_parser = parse_kv)]
        headers: Vec<(String, String)>,
    },
    /// Replay the message history for a conversation.
    Replay {
        #[arg(long)]
        conversation_id: String,
        /// Starting position label; ignored when `--cursor` is set.
        #[arg(long)]
        from: Option<String>,
        /// Resume token from a prior response.
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, clap::ValueEnum)]
pub enum TransitionKind {
    Resolve,
    Reopen,
    Archive,
}

impl From<TransitionKind> for BusConversationTransition {
    fn from(t: TransitionKind) -> Self {
        match t {
            TransitionKind::Resolve => Self::Resolve,
            TransitionKind::Reopen => Self::Reopen,
            TransitionKind::Archive => Self::Archive,
        }
    }
}

async fn run_list(
    ops: &OpsClient,
    state: Option<&str>,
    participant: Option<&str>,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let filter = BusConversationFilter {
        state: state.map(str::to_owned),
        participant: participant.map(str::to_owned),
    };
    let resp = ops.client().list_bus_conversations(&filter).await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&resp)?),
        OutputFormat::Text => {
            info!(count = resp.count, "Bus conversations");
            for c in &resp.conversations {
                info!(
                    conversation_id = %c.conversation_id,
                    namespace = %c.namespace,
                    tenant = %c.tenant,
                    state = ?c.state,
                    participants = ?c.participants,
                    "Conversation"
                );
            }
        }
    }
    Ok(())
}

async fn run_create(
    ops: &OpsClient,
    conversation_id: &str,
    title: Option<&str>,
    participants: &[String],
    events_topic: Option<&str>,
    labels: &[(String, String)],
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let req = RegisterBusConversation {
        conversation_id: conversation_id.to_owned(),
        title: title.map(str::to_owned),
        participants: participants.to_vec(),
        events_topic: events_topic.map(str::to_owned),
        labels: labels.iter().cloned().collect::<HashMap<_, _>>(),
    };
    let c = ops.client().register_bus_conversation(&req).await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&c)?),
        OutputFormat::Text => info!(
            conversation_id = %c.conversation_id,
            events_topic = %c.events_topic,
            "Conversation created"
        ),
    }
    Ok(())
}

async fn run_update(
    ops: &OpsClient,
    conversation_id: &str,
    title: Option<&str>,
    participants: Option<&[String]>,
    labels: Option<&[(String, String)]>,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let req = UpdateBusConversation {
        title: title.map(str::to_owned),
        participants: participants.map(<[String]>::to_vec),
        labels: labels.map(|kvs| kvs.iter().cloned().collect::<HashMap<_, _>>()),
    };
    let c = ops
        .client()
        .update_bus_conversation(conversation_id, &req)
        .await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&c)?),
        OutputFormat::Text => info!(
            conversation_id = %c.conversation_id,
            "Conversation updated"
        ),
    }
    Ok(())
}

async fn run_append(
    ops: &OpsClient,
    conversation_id: &str,
    payload: &str,
    sender: Option<&str>,
    headers: &[(String, String)],
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let payload = parse_json_arg(payload)?;
    let req = AppendBusConversationMessage {
        payload,
        sender: sender.map(str::to_owned),
        headers: headers.iter().cloned().collect(),
    };
    let receipt = ops
        .client()
        .append_bus_conversation_message(conversation_id, &req)
        .await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&receipt)?),
        OutputFormat::Text => info!(
            conversation_id = %receipt.conversation_id,
            events_topic = %receipt.events_topic,
            partition = receipt.partition,
            offset = receipt.offset,
            "Message appended"
        ),
    }
    Ok(())
}

async fn run_replay(
    ops: &OpsClient,
    conversation_id: &str,
    from: Option<&str>,
    cursor: Option<&str>,
    limit: Option<usize>,
    timeout_ms: Option<u64>,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let params = ReplayBusConversationParams {
        from: from.map(str::to_owned),
        limit,
        timeout_ms,
        cursor: cursor.map(str::to_owned),
    };
    let resp = ops
        .client()
        .replay_bus_conversation_messages(conversation_id, &params)
        .await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&resp)?),
        OutputFormat::Text => {
            info!(
                conversation_id = %resp.conversation_id,
                events_topic = %resp.events_topic,
                message_count = resp.messages.len(),
                exit_reason = ?resp.exit_reason,
                cursor = resp.cursor.as_deref().unwrap_or(""),
                "Conversation replay"
            );
            for m in &resp.messages {
                info!(
                    partition = m.partition,
                    offset = m.offset,
                    timestamp = %m.timestamp,
                    payload = %m.payload,
                    "Message"
                );
            }
        }
    }
    Ok(())
}

async fn run_transition(
    ops: &OpsClient,
    conversation_id: &str,
    transition: &TransitionKind,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let c = ops
        .client()
        .transition_bus_conversation(
            conversation_id,
            BusConversationTransition::from(transition.clone()),
        )
        .await?;
    match format {
        OutputFormat::Json => info!("{}", serde_json::to_string_pretty(&c)?),
        OutputFormat::Text => info!(
            conversation_id = %c.conversation_id,
            state = ?c.state,
            "Conversation transitioned"
        ),
    }
    Ok(())
}

pub async fn run(
    ops: &OpsClient,
    args: &ConversationsArgs,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    match &args.command {
        ConversationsCommand::List { state, participant } => {
            run_list(ops, state.as_deref(), participant.as_deref(), format).await?;
        }
        ConversationsCommand::Get { conversation_id } => {
            let c = ops.client().get_bus_conversation(conversation_id).await?;
            info!("{}", serde_json::to_string_pretty(&c)?);
        }
        ConversationsCommand::Create {
            conversation_id,
            title,
            participants,
            events_topic,
            labels,
        } => {
            run_create(
                ops,
                conversation_id,
                title.as_deref(),
                participants,
                events_topic.as_deref(),
                labels,
                format,
            )
            .await?;
        }
        ConversationsCommand::Update {
            conversation_id,
            title,
            participants,
            labels,
        } => {
            run_update(
                ops,
                conversation_id,
                title.as_deref(),
                participants.as_deref(),
                labels.as_deref(),
                format,
            )
            .await?;
        }
        ConversationsCommand::Delete { conversation_id } => {
            ops.client()
                .delete_bus_conversation(conversation_id)
                .await?;
            info!(conversation_id = %conversation_id, "Conversation deleted");
        }
        ConversationsCommand::Transition {
            conversation_id,
            transition,
        } => {
            run_transition(ops, conversation_id, transition, format).await?;
        }
        ConversationsCommand::Append {
            conversation_id,
            payload,
            sender,
            headers,
        } => {
            run_append(
                ops,
                conversation_id,
                payload,
                sender.as_deref(),
                headers,
                format,
            )
            .await?;
        }
        ConversationsCommand::Replay {
            conversation_id,
            from,
            cursor,
            limit,
            timeout_ms,
        } => {
            run_replay(
                ops,
                conversation_id,
                from.as_deref(),
                cursor.as_deref(),
                *limit,
                *timeout_ms,
                format,
            )
            .await?;
        }
    }
    Ok(())
}
