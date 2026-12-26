use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::config::EmbeddingConfig;
use crate::error::EmbeddingError;
use crate::provider::EmbeddingProvider;

/// Maximum bytes read from an embedding API error response (64 KiB).
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Maximum bytes read from a successful embedding API response (16 MiB).
const MAX_EMBEDDING_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum error-body snippet included in returned error messages.
const MAX_ERROR_SNIPPET_BYTES: usize = 512;

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, EmbeddingError> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| EmbeddingError::HttpError(e.without_url().to_string()))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(EmbeddingError::ParseError(format!(
                "embedding response body exceeds maximum of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn truncate_snippet(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...[truncated]", &s[..cut])
}

/// An embedding provider that calls an OpenAI-compatible `/v1/embeddings` API.
pub struct HttpEmbeddingProvider {
    client: reqwest::Client,
    endpoint: String,
    model: String,
    api_key: String,
}

impl HttpEmbeddingProvider {
    /// Create a new HTTP embedding provider from the given configuration.
    pub fn new(config: EmbeddingConfig) -> Result<Self, EmbeddingError> {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(Duration::from_secs(config.timeout_seconds))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| EmbeddingError::HttpError(e.to_string()))?;

        Ok(Self::with_client(config, client))
    }

    /// Create a new HTTP embedding provider using a preconfigured `reqwest::Client`
    /// (for example, one built from `[tls.client]` policy).
    #[must_use]
    pub fn with_client(config: EmbeddingConfig, client: reqwest::Client) -> Self {
        Self {
            client,
            endpoint: config.endpoint,
            model: config.model,
            api_key: config.api_key,
        }
    }
}

/// `OpenAI` embeddings API request body.
#[derive(Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a str,
}

/// `OpenAI` embeddings API response.
#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingData>,
}

/// A single embedding result.
#[derive(Deserialize)]
struct EmbeddingData {
    embedding: Vec<f32>,
}

#[async_trait]
impl EmbeddingProvider for HttpEmbeddingProvider {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        debug!(model = %self.model, text_len = text.len(), "requesting embedding");

        let request_body = EmbeddingRequest {
            model: &self.model,
            input: text,
        };

        let response = self
            .client
            .post(&self.endpoint)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&request_body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    EmbeddingError::Timeout
                } else {
                    EmbeddingError::HttpError(e.without_url().to_string())
                }
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let raw = read_bounded_bytes(response, MAX_ERROR_BODY_BYTES)
                .await
                .unwrap_or_default();
            let body = String::from_utf8_lossy(&raw);
            return Err(EmbeddingError::ApiError(format!(
                "status {status}: {}",
                truncate_snippet(&body, MAX_ERROR_SNIPPET_BYTES)
            )));
        }

        let raw = read_bounded_bytes(response, MAX_EMBEDDING_RESPONSE_BYTES).await?;
        let result: EmbeddingResponse =
            serde_json::from_slice(&raw).map_err(|e| EmbeddingError::ParseError(e.to_string()))?;

        result
            .data
            .into_iter()
            .next()
            .map(|d| d.embedding)
            .ok_or_else(|| EmbeddingError::ParseError("empty response data".to_owned()))
    }
}
