use crate::{OpsClient, OpsError};
use acteon_client::{
    DlqAcknowledgeRequest, DlqClaimRequest, DlqClaimResponse, DlqDiscardRequest, DlqPageResponse,
    DlqRecord, DlqResolveRequest, ListDlqParams, PermitReference,
};

impl OpsClient {
    pub async fn dlq_entries(&self, params: &ListDlqParams) -> Result<DlqPageResponse, OpsError> {
        Ok(self.inner.dlq_entries(params).await?)
    }
    pub async fn dlq_entry(&self, id: &str) -> Result<DlqRecord, OpsError> {
        Ok(self.inner.dlq_entry(id).await?)
    }
    pub async fn dlq_claim(
        &self,
        id: &str,
        request: &DlqClaimRequest,
    ) -> Result<DlqClaimResponse, OpsError> {
        Ok(self.inner.dlq_claim(id, request).await?)
    }
    pub async fn dlq_replay(
        &self,
        id: &str,
        claim_token: &str,
        permits: Option<&[PermitReference]>,
    ) -> Result<DlqRecord, OpsError> {
        Ok(self.inner.dlq_replay(id, claim_token, permits).await?)
    }
    pub async fn dlq_acknowledge(
        &self,
        id: &str,
        request: &DlqAcknowledgeRequest,
    ) -> Result<DlqRecord, OpsError> {
        Ok(self.inner.dlq_acknowledge(id, request).await?)
    }
    pub async fn dlq_discard(
        &self,
        id: &str,
        request: &DlqDiscardRequest,
    ) -> Result<DlqRecord, OpsError> {
        Ok(self.inner.dlq_discard(id, request).await?)
    }
    pub async fn dlq_resolve(
        &self,
        id: &str,
        request: &DlqResolveRequest,
    ) -> Result<DlqRecord, OpsError> {
        Ok(self.inner.dlq_resolve(id, request).await?)
    }
}
