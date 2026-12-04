use crate::tools::ManageDlqParams;
use acteon_ops::{
    OpsClient,
    acteon_client::{DlqTokenRequest, ListDlqParams, PermitReference},
};
use serde_json::Value;

pub(crate) async fn manage(ops: &OpsClient, params: ManageDlqParams) -> Result<Value, String> {
    async fn run(
        ops: &OpsClient,
        p: ManageDlqParams,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let data = p.data.unwrap_or_else(|| serde_json::json!({}));
        if p.action == "stats" {
            return Ok(serde_json::to_value(ops.dlq_stats().await?)?);
        }
        if p.action == "list" {
            let query: ListDlqParams = serde_json::from_value(data)?;
            return Ok(serde_json::to_value(ops.dlq_entries(&query).await?)?);
        }
        if p.action == "drain" {
            return Err("destructive drain was removed; use explicit recovery".into());
        }
        let id = p.id.ok_or("'id' is required")?;
        Ok(match p.action.as_str() {
            "get" => serde_json::to_value(ops.dlq_entry(&id).await?)?,
            "claim" => {
                serde_json::to_value(ops.dlq_claim(&id, &serde_json::from_value(data)?).await?)?
            }
            "replay" => {
                let request: DlqTokenRequest = serde_json::from_value(data)?;
                let permits: Option<Vec<PermitReference>> = p
                    .permits
                    .map(|items| items.into_iter().map(serde_json::from_value).collect())
                    .transpose()?;
                serde_json::to_value(
                    ops.dlq_replay(&id, &request.claim_token, permits.as_deref())
                        .await?,
                )?
            }
            "acknowledge" => serde_json::to_value(
                ops.dlq_acknowledge(&id, &serde_json::from_value(data)?)
                    .await?,
            )?,
            "discard" => {
                serde_json::to_value(ops.dlq_discard(&id, &serde_json::from_value(data)?).await?)?
            }
            "resolve" => {
                serde_json::to_value(ops.dlq_resolve(&id, &serde_json::from_value(data)?).await?)?
            }
            _ => return Err("unknown DLQ operation".into()),
        })
    }
    run(ops, params).await.map_err(|error| error.to_string())
}
