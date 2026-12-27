//! Common utilities for deployment templates
//!
//! Shared functions used by vLLM, SGLang, and other inference server templates.
//! This module consolidates retry logic and environment parsing; waiting for
//! readiness lives in `deploy::wait`.

use crate::error::{CliError, DeployError};
use basilica_sdk::types::{CreateDeploymentRequest, DeploymentResponse};
use basilica_sdk::TemplarClient;
use std::collections::HashMap;
use std::time::Duration;

/// Maximum retries for transient failures
pub const MAX_RETRIES: u32 = 3;

/// Initial retry delay in milliseconds
pub const INITIAL_RETRY_DELAY_MS: u64 = 500;

/// Parse KEY=VALUE environment variable strings into a HashMap
pub fn parse_env_vars(env: &[String]) -> Result<HashMap<String, String>, DeployError> {
    let mut map = HashMap::new();

    for entry in env {
        let mut parts = entry.splitn(2, '=');
        let key = parts.next().ok_or_else(|| DeployError::Validation {
            message: format!("Invalid env var format: '{}'", entry),
        })?;
        let value = parts.next().ok_or_else(|| DeployError::Validation {
            message: format!("Invalid env var format: '{}'. Use KEY=VALUE", entry),
        })?;

        map.insert(key.to_string(), value.to_string());
    }

    Ok(map)
}

/// Create deployment with exponential backoff retry
pub async fn create_with_retry(
    client: &TemplarClient,
    request: CreateDeploymentRequest,
) -> Result<DeploymentResponse, CliError> {
    use rand::RngExt;

    let mut last_error = None;
    let mut delay = Duration::from_millis(INITIAL_RETRY_DELAY_MS);

    for attempt in 0..MAX_RETRIES {
        match client.create_deployment(request.clone()).await {
            Ok(response) => return Ok(response),
            Err(e) if is_quota_exceeded(&e) => {
                return Err(CliError::Deploy(DeployError::QuotaExceeded {
                    message: extract_quota_message(&e),
                }));
            }
            Err(e) if e.is_retryable() => {
                last_error = Some(e);
                if attempt < MAX_RETRIES - 1 {
                    let jitter_factor = rand::rng().random_range(0.75..1.25);
                    let jittered_delay = delay.mul_f64(jitter_factor);
                    tokio::time::sleep(jittered_delay).await;
                    delay *= 2;
                }
            }
            Err(e) => return Err(CliError::Api(e)),
        }
    }

    Err(CliError::Api(last_error.unwrap()))
}

/// Check if API error indicates quota exceeded
pub fn is_quota_exceeded(error: &basilica_sdk::error::ApiError) -> bool {
    match error {
        basilica_sdk::error::ApiError::QuotaExceeded { .. } => true,
        basilica_sdk::error::ApiError::ApiResponse { status, message } => {
            *status == 403
                || *status == 429
                || message.to_lowercase().contains("quota")
                || message.to_lowercase().contains("limit exceeded")
        }
        _ => false,
    }
}

/// Extract quota message from API error
pub fn extract_quota_message(error: &basilica_sdk::error::ApiError) -> String {
    match error {
        basilica_sdk::error::ApiError::QuotaExceeded { message } => message.clone(),
        basilica_sdk::error::ApiError::ApiResponse { message, .. } => message.clone(),
        _ => error.to_string(),
    }
}
