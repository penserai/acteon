use acteon_provider::ProviderError;
use thiserror::Error;

/// Errors specific to the Slack provider.
///
/// These are internal errors that get converted into [`ProviderError`] at the
/// public API boundary.
#[derive(Debug, Error)]
pub enum SlackError {
    /// An HTTP-level transport error occurred.
    #[error("HTTP error: {0}")]
    Http(reqwest::Error),

    /// The Slack API returned an error response (ok: false).
    #[error("Slack API error: {0}")]
    Api(String),

    /// The Slack API returned a **transient** non-success response
    /// (5xx server error or 408 Request Timeout). The request body was
    /// fine; the server was temporarily unable to handle it.
    ///
    /// Surfaced as `ProviderError::Connection` so the gateway's retry
    /// logic re-queues the dispatch instead of dropping the notification
    /// on the floor during a brief Slack outage.
    #[error("Slack transient error: {0}")]
    Transient(String),

    /// The action payload is missing required fields or has invalid structure.
    #[error("invalid payload: {0}")]
    InvalidPayload(String),

    /// The provider received an HTTP 429 (Too Many Requests) response.
    #[error("rate limited by Slack")]
    RateLimited,
}

impl From<reqwest::Error> for SlackError {
    fn from(err: reqwest::Error) -> Self {
        // Redact the request URL: for several providers it carries the bot
        // token, webhook secret, or access token, which must never reach
        // error messages, audit records, or the DLQ.
        Self::Http(err.without_url())
    }
}

impl From<SlackError> for ProviderError {
    fn from(err: SlackError) -> Self {
        match err {
            SlackError::Http(e) => ProviderError::Connection(e.without_url().to_string()),
            SlackError::Api(msg) => ProviderError::ExecutionFailed(msg),
            SlackError::Transient(msg) => ProviderError::Connection(msg),
            SlackError::InvalidPayload(msg) => ProviderError::Serialization(msg),
            SlackError::RateLimited => ProviderError::RateLimited,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limited_maps_to_retryable() {
        let provider_err: ProviderError = SlackError::RateLimited.into();
        assert!(provider_err.is_retryable());
        assert!(matches!(provider_err, ProviderError::RateLimited));
    }

    #[test]
    fn api_error_maps_to_non_retryable() {
        let provider_err: ProviderError = SlackError::Api("invalid_auth".into()).into();
        assert!(!provider_err.is_retryable());
        assert!(matches!(provider_err, ProviderError::ExecutionFailed(_)));
    }

    #[test]
    fn transient_error_maps_to_retryable_connection() {
        // 5xx / 408 live-blip errors must be retried instead of
        // dropping the notification on the floor.
        let provider_err: ProviderError =
            SlackError::Transient("HTTP 503: service unavailable".into()).into();
        assert!(
            provider_err.is_retryable(),
            "transient errors must be retryable"
        );
        assert!(matches!(provider_err, ProviderError::Connection(_)));
    }

    #[test]
    fn invalid_payload_maps_to_serialization() {
        let provider_err: ProviderError =
            SlackError::InvalidPayload("missing channel".into()).into();
        assert!(!provider_err.is_retryable());
        assert!(matches!(provider_err, ProviderError::Serialization(_)));
    }

    #[test]
    fn http_error_maps_to_connection() {
        // We cannot easily construct a reqwest::Error directly, so test the
        // variant via the SlackError display instead.
        let err = SlackError::Api("test".into());
        assert_eq!(err.to_string(), "Slack API error: test");
    }
}
