//! Canonical webhook response transport shared by both public adapters.
//!
//! Request construction remains adapter-specific because the legacy provider
//! and the integration expose different methods, authentication, payload, and
//! attachment contracts. This module centralizes bounded reads, status
//! classification, JSON fallback, header capture, and HTTP 429 behavior without
//! changing either adapter's compatibility mode.

use crate::{ProviderError, truncate_error_body};
use acteon_core::ProviderResponse;

/// Behavior that intentionally differs between the legacy and extended
/// adapters. Keeping it explicit prevents consolidation from silently changing
/// retry or response-shape semantics.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // Every switch records a compatibility difference.
pub struct WebhookResponseContract<'a> {
    /// Empty means the standard HTTP 2xx range.
    pub success_status_codes: &'a [u16],
    pub success_body_limit: usize,
    pub error_body_limit: usize,
    pub overflow_is_error: bool,
    pub body_read_error_is_error: bool,
    pub include_raw_non_json_body: bool,
    pub capture_headers: bool,
    pub rate_limit_is_error: bool,
    pub truncate_failure_body: bool,
}

impl WebhookResponseContract<'_> {
    fn is_success(self, status: u16) -> bool {
        if self.success_status_codes.is_empty() {
            (200..300).contains(&status)
        } else {
            self.success_status_codes.contains(&status)
        }
    }
}

struct BoundedBody {
    bytes: Vec<u8>,
    overflowed: bool,
}

async fn read_body(
    mut response: reqwest::Response,
    max_bytes: usize,
    read_error_is_error: bool,
) -> Result<BoundedBody, ProviderError> {
    let mut bytes = Vec::with_capacity(max_bytes.min(1024));
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Err(error) if read_error_is_error => {
                return Err(ProviderError::ExecutionFailed(
                    error.without_url().to_string(),
                ));
            }
            Ok(None) | Err(_) => {
                return Ok(BoundedBody {
                    bytes,
                    overflowed: false,
                });
            }
        };
        let remaining = max_bytes.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            return Ok(BoundedBody {
                bytes,
                overflowed: true,
            });
        }
        bytes.extend_from_slice(&chunk);
        if bytes.len() == max_bytes {
            // Pull one more chunk so an exactly-at-limit response is not
            // falsely classified as overflow.
            match response.chunk().await {
                Ok(Some(_)) => {
                    return Ok(BoundedBody {
                        bytes,
                        overflowed: true,
                    });
                }
                Err(error) if read_error_is_error => {
                    return Err(ProviderError::ExecutionFailed(
                        error.without_url().to_string(),
                    ));
                }
                Ok(None) | Err(_) => {
                    return Ok(BoundedBody {
                        bytes,
                        overflowed: false,
                    });
                }
            }
        }
    }
}

/// Interpret one webhook response under an explicit compatibility contract.
pub async fn interpret_webhook_response(
    response: reqwest::Response,
    contract: WebhookResponseContract<'_>,
) -> Result<ProviderResponse, ProviderError> {
    let status = response.status();
    let status_code = status.as_u16();
    let success = contract.is_success(status_code);
    let headers = if contract.capture_headers {
        response
            .headers()
            .iter()
            .filter_map(|(key, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (key.to_string(), value.to_owned()))
            })
            .collect()
    } else {
        std::collections::HashMap::new()
    };
    if status_code == 429 && contract.rate_limit_is_error {
        return Err(ProviderError::RateLimited);
    }
    let limit = if success {
        contract.success_body_limit
    } else {
        contract.error_body_limit
    };
    let body = read_body(response, limit, contract.body_read_error_is_error).await?;
    if body.overflowed && contract.overflow_is_error {
        return Err(ProviderError::ExecutionFailed(format!(
            "webhook response exceeds {limit} bytes"
        )));
    }
    let text = String::from_utf8_lossy(&body.bytes);
    let text = if !success && contract.truncate_failure_body {
        truncate_error_body(&text)
    } else {
        text.into_owned()
    };
    let payload = serde_json::from_str(&text).unwrap_or_else(|_| {
        if contract.include_raw_non_json_body {
            serde_json::json!({"status_code": status_code, "body": text})
        } else {
            serde_json::json!({"status_code": status_code})
        }
    });
    let mut interpreted = if success {
        ProviderResponse::success(payload)
    } else {
        ProviderResponse::failure(payload)
    };
    interpreted.headers = headers;
    Ok(interpreted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_core::ResponseStatus;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn response(status: u16, body: &str) -> reqwest::Response {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let body = body.to_owned();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await.unwrap();
            let wire = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nX-Test: shared\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(wire.as_bytes()).await.unwrap();
        });
        reqwest::get(format!("http://{address}")).await.unwrap()
    }

    fn legacy_contract() -> WebhookResponseContract<'static> {
        WebhookResponseContract {
            success_status_codes: &[],
            success_body_limit: 8,
            error_body_limit: 8,
            overflow_is_error: true,
            body_read_error_is_error: true,
            include_raw_non_json_body: false,
            capture_headers: false,
            rate_limit_is_error: false,
            truncate_failure_body: false,
        }
    }

    fn extended_contract() -> WebhookResponseContract<'static> {
        WebhookResponseContract {
            success_status_codes: &[],
            success_body_limit: 8,
            error_body_limit: 8,
            overflow_is_error: false,
            body_read_error_is_error: false,
            include_raw_non_json_body: true,
            capture_headers: true,
            rate_limit_is_error: true,
            truncate_failure_body: true,
        }
    }

    #[tokio::test]
    async fn adapters_share_bounds_without_erasing_overflow_contracts() {
        let error = interpret_webhook_response(response(200, "abcdefghi").await, legacy_contract())
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::ExecutionFailed(_)));

        let result =
            interpret_webhook_response(response(200, "abcdefghi").await, extended_contract())
                .await
                .unwrap();
        assert_eq!(result.body["body"], "abcdefgh");
        assert_eq!(
            result.headers.get("x-test").map(String::as_str),
            Some("shared")
        );
    }

    #[tokio::test]
    async fn rate_limit_compatibility_is_explicit() {
        let legacy = interpret_webhook_response(response(429, "busy").await, legacy_contract())
            .await
            .unwrap();
        assert_eq!(legacy.status, ResponseStatus::Failure);
        assert_eq!(legacy.body, serde_json::json!({"status_code": 429}));

        let extended =
            interpret_webhook_response(response(429, "busy").await, extended_contract()).await;
        assert!(matches!(extended, Err(ProviderError::RateLimited)));
    }

    #[tokio::test]
    async fn explicit_success_codes_use_the_same_parser() {
        let mut contract = extended_contract();
        contract.success_status_codes = &[202];
        let accepted = interpret_webhook_response(response(202, "{\"ok\":1}").await, contract)
            .await
            .unwrap();
        assert_eq!(accepted.status, ResponseStatus::Success);
        let ordinary = interpret_webhook_response(response(200, "ok").await, contract)
            .await
            .unwrap();
        assert_eq!(ordinary.status, ResponseStatus::Failure);
    }
}
