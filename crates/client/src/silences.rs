//! Silences CRUD — thin HTTP wrappers for the `/v1/silences` endpoints.
//!
//! Silences are tenant-scoped time-bounded label-pattern mutes that
//! suppress dispatched actions during the active window. See the
//! feature page at `docs/book/features/silences.md` for the full model.

pub use acteon_core::{MatchOp, Silence, SilenceMatcher};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{ActeonClient, Error};

/// Request body for creating a silence.
#[derive(Debug, Clone, Serialize)]
pub struct CreateSilenceRequest {
    pub matchers: Vec<SilenceMatcher>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u64>,
    pub comment: String,
}

/// Request body for updating a silence.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateSilenceRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// Response shape from silence endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SilenceResponse {
    pub id: String,
    pub namespace: String,
    pub tenant: String,
    pub matchers: Vec<SilenceMatcher>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub created_by: String,
    pub comment: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub active: bool,
}

/// Paginated list of silences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListSilencesResponse {
    pub silences: Vec<SilenceResponse>,
    pub count: usize,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub examined: usize,
    #[serde(default)]
    pub index_migration: bool,
}

/// Query parameters for listing silences.
#[derive(Debug, Clone, Default)]
pub struct ListSilencesQuery {
    pub include_expired: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub cursor: Option<String>,
}

impl ActeonClient {
    /// Create a new silence.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), acteon_client::Error> {
    /// use acteon_client::{ActeonClient, CreateSilenceRequest, MatchOp, SilenceMatcher};
    ///
    /// let client = ActeonClient::new("http://localhost:8080");
    /// let req = CreateSilenceRequest {
    ///     matchers: vec![
    ///         SilenceMatcher::new("severity", "warning", MatchOp::Equal).unwrap(),
    ///     ],
    ///     starts_at: None,
    ///     ends_at: None,
    ///     duration_seconds: Some(3600),
    ///     comment: "deploy window".into(),
    /// };
    /// let silence = client.create_silence(&req).await?;
    /// println!("created silence {}", silence.id);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_silence(
        &self,
        req: &CreateSilenceRequest,
    ) -> Result<SilenceResponse, Error> {
        let url = format!("{}/v1/silences", self.base_url);
        let response = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            response
                .json::<SilenceResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("failed to create silence: {}", response.status()),
            })
        }
    }

    /// List silences, filtered by expiry within the credential context.
    pub async fn list_silences(
        &self,
        query: &ListSilencesQuery,
    ) -> Result<ListSilencesResponse, Error> {
        let url = format!("{}/v1/silences", self.base_url);
        let mut req = self.add_auth(self.client.get(&url));
        if query.include_expired {
            req = req.query(&[("include_expired", "true")]);
        }
        if let Some(limit) = query.limit {
            req = req.query(&[("limit", limit.to_string())]);
        }
        if let Some(offset) = query.offset {
            req = req.query(&[("offset", offset.to_string())]);
        }
        if let Some(ref cursor) = query.cursor {
            req = req.query(&[("cursor", cursor.as_str())]);
        }

        let response = req
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            response
                .json::<ListSilencesResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("failed to list silences: {}", response.status()),
            })
        }
    }

    /// Fetch a single silence by ID.
    pub async fn get_silence(&self, id: &str) -> Result<Option<SilenceResponse>, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/silences/{encoded_id}", self.base_url);
        let response = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            response
                .json::<SilenceResponse>()
                .await
                .map(Some)
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("failed to get silence: {}", response.status()),
            })
        }
    }

    /// Extend the end time or edit the comment on an existing silence.
    pub async fn update_silence(
        &self,
        id: &str,
        req: &UpdateSilenceRequest,
    ) -> Result<SilenceResponse, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/silences/{encoded_id}", self.base_url);
        let response = self
            .add_auth(self.client.put(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            response
                .json::<SilenceResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("failed to update silence: {}", response.status()),
            })
        }
    }

    /// Expire a silence immediately by ID.
    pub async fn delete_silence(&self, id: &str) -> Result<(), Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/silences/{encoded_id}", self.base_url);
        let response = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("failed to delete silence: {}", response.status()),
            })
        }
    }
}
