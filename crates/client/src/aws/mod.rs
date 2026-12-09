//! Convenience helpers for creating AWS-targeted actions.
//!
//! Provides builder types for each supported AWS provider:
//! [`sns`], [`lambda`], [`eventbridge`], [`sqs`], [`s3`], [`ec2`], and [`autoscaling`].
//!
//! # Example
//!
//! ```no_run
//! use acteon_client::aws;
//!
//! // Publish to SNS
//! let action = aws::sns::publish()
//!     .message("Server alert: CPU high")
//!     .subject("Alert")
//!     .build();
//!
//! // Invoke Lambda
//! let action = aws::lambda::invoke()
//!     .payload(serde_json::json!({"key": "value"}))
//!     .build();
//!
//! // Put to S3
//! let action = aws::s3::put_object()
//!     .bucket("my-bucket")
//!     .key("path/to/object.json")
//!     .body(r#"{"hello":"world"}"#)
//!     .content_type("application/json")
//!     .build();
//! ```

// =============================================================================
// SNS
// =============================================================================

pub mod autoscaling;
pub mod ec2;
pub mod eventbridge;
pub mod lambda;
pub mod s3;
pub mod sns;
pub mod sqs;
#[cfg(test)]
mod tests;
