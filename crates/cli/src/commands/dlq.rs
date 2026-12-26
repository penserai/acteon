use crate::OutputFormat;
use acteon_ops::{
    OpsClient,
    acteon_client::{
        DlqAcknowledgeRequest, DlqClaimRequest, DlqDiscardRequest, DlqResolution,
        DlqResolveRequest, ListDlqParams, PermitReference,
    },
};
use clap::{Args, Subcommand, ValueEnum};
use tracing::info;

#[derive(Args, Debug)]
pub struct DlqArgs {
    #[command(subcommand)]
    pub command: DlqCommand,
}
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Resolution {
    Acknowledged,
    Discarded,
}
#[derive(Subcommand, Debug)]
pub enum DlqCommand {
    /// Show bounded dead-letter statistics.
    Stats,
    /// Removed destructive operation; use explicit recovery commands.
    Drain,
    /// List metadata; follow `next_cursor` even for empty pages.
    List {
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        include_resolved: bool,
    },
    /// Inspect the original input and recorded result.
    Get { id: String },
    /// Claim using a stable UUID. Reuse it after a lost response.
    Claim {
        id: String,
        #[arg(long)]
        request_id: String,
        #[arg(long, default_value_t = 60)]
        lease_seconds: u32,
    },
    /// Replay through current admission; inspect the recorded outcome for success.
    Replay {
        id: String,
        #[arg(long, env = "ACTEON_DLQ_CLAIM_TOKEN")]
        claim_token: String,
        #[arg(long, help = "JSON array of current permit references")]
        permits: Option<String>,
    },
    /// Record a verified resolution receipt.
    Acknowledge {
        id: String,
        #[arg(long, env = "ACTEON_DLQ_CLAIM_TOKEN")]
        claim_token: String,
        #[arg(long)]
        receipt: String,
    },
    /// Explicitly discard a claimed entry with a reason.
    Discard {
        id: String,
        #[arg(long, env = "ACTEON_DLQ_CLAIM_TOKEN")]
        claim_token: String,
        #[arg(long)]
        reason: String,
    },
    /// Reconcile an uncertain or recorded attempt without dispatching.
    Resolve {
        id: String,
        #[arg(long)]
        attempt_id: String,
        #[arg(long, value_enum)]
        resolution: Resolution,
        #[arg(long)]
        evidence: String,
    },
}

pub async fn run(ops: &OpsClient, args: &DlqArgs, _format: &OutputFormat) -> anyhow::Result<()> {
    let result = match &args.command {
        DlqCommand::Stats => serde_json::to_value(ops.dlq_stats().await?)?,
        DlqCommand::Drain => anyhow::bail!(
            "destructive drain was removed; use dlq list, claim, replay, acknowledge, discard or resolve"
        ),
        DlqCommand::List {
            cursor,
            limit,
            include_resolved,
        } => serde_json::to_value(
            ops.dlq_entries(&ListDlqParams {
                cursor: cursor.clone(),
                limit: *limit,
                include_resolved: *include_resolved,
            })
            .await?,
        )?,
        DlqCommand::Get { id } => serde_json::to_value(ops.dlq_entry(id).await?)?,
        DlqCommand::Claim {
            id,
            request_id,
            lease_seconds,
        } => serde_json::to_value(
            ops.dlq_claim(
                id,
                &DlqClaimRequest {
                    request_id: request_id.clone(),
                    lease_seconds: *lease_seconds,
                },
            )
            .await?,
        )?,
        DlqCommand::Replay {
            id,
            claim_token,
            permits,
        } => {
            let permits: Option<Vec<PermitReference>> =
                permits.as_deref().map(serde_json::from_str).transpose()?;
            serde_json::to_value(ops.dlq_replay(id, claim_token, permits.as_deref()).await?)?
        }
        DlqCommand::Acknowledge {
            id,
            claim_token,
            receipt,
        } => serde_json::to_value(
            ops.dlq_acknowledge(
                id,
                &DlqAcknowledgeRequest {
                    claim_token: claim_token.clone(),
                    receipt: receipt.clone(),
                },
            )
            .await?,
        )?,
        DlqCommand::Discard {
            id,
            claim_token,
            reason,
        } => serde_json::to_value(
            ops.dlq_discard(
                id,
                &DlqDiscardRequest {
                    claim_token: claim_token.clone(),
                    reason: reason.clone(),
                },
            )
            .await?,
        )?,
        DlqCommand::Resolve {
            id,
            attempt_id,
            resolution,
            evidence,
        } => serde_json::to_value(
            ops.dlq_resolve(
                id,
                &DlqResolveRequest {
                    attempt_id: attempt_id.clone(),
                    resolution: match resolution {
                        Resolution::Acknowledged => DlqResolution::Acknowledged,
                        Resolution::Discarded => DlqResolution::Discarded,
                    },
                    evidence: evidence.clone(),
                },
            )
            .await?,
        )?,
    };
    info!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
