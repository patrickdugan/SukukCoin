use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use reqwest::{redirect::Policy, Client, StatusCode};
use serde_json::json;
use std::time::Duration;
use sukukcoin_interfaces::PerpResult;
use tokio::time::sleep;

const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_ATTEMPTS: u8 = 3;
const REQUEST_RETRY_BASE_DELAY_MS: u64 = 150;
const MAX_ERROR_BODY_CHARS: usize = 256;

fn truncate_error_body(body: &str) -> String {
    body.chars().take(MAX_ERROR_BODY_CHARS).collect()
}

#[async_trait]
pub trait PerpAdapter {
    async fn sell_short(&self, market_id: u16) -> Result<PerpResult>;
}

#[derive(Default, Clone, Copy)]
pub struct MockPerpAdapter;

#[async_trait]
impl PerpAdapter for MockPerpAdapter {
    async fn sell_short(&self, _market_id: u16) -> Result<PerpResult> {
        Ok(PerpResult {
            success: true,
            closed_position: true,
            pnl_lamports: 2_000,
            tx_ref: Some("mock-perp".to_string()),
            error_message: None,
        })
    }
}

pub struct DriftPerpAdapter {
    client: Client,
    close_endpoint: Option<String>,
    api_token: Option<String>,
    dry_run: bool,
    request_timeout: Duration,
    max_request_attempts: u8,
}

impl DriftPerpAdapter {
    pub fn new(close_endpoint: Option<String>, api_token: Option<String>, dry_run: bool) -> Self {
        // Disable redirects to prevent Bearer token leakage or SSRF redirect bypass.
        let client = Client::builder()
            .redirect(Policy::none())
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            close_endpoint,
            api_token,
            dry_run,
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            max_request_attempts: DEFAULT_REQUEST_ATTEMPTS,
        }
    }

    fn auth_header(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(token) = self.api_token.as_ref() {
            req.bearer_auth(token)
        } else {
            req
        }
    }

    fn add_request_hints(
        &self,
        request: reqwest::RequestBuilder,
        action: &str,
    ) -> reqwest::RequestBuilder {
        request
            .timeout(self.request_timeout)
            .header("x-sukuk-request-action", action)
    }

    async fn request_json_with_retries<F>(
        &self,
        action: &str,
        mut make_request: F,
    ) -> Result<serde_json::Value>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        for attempt in 1..=self.max_request_attempts {
            let request = self.add_request_hints(make_request(), action);
            let response = request.send().await;
            match response {
                Ok(response) => {
                    let status = response.status();
                    if status != StatusCode::OK && status != StatusCode::NO_CONTENT {
                        let body = response
                            .text()
                            .await
                            .unwrap_or_else(|_| "<unreadable body>".to_string());
                        if status.is_server_error()
                            || status == StatusCode::TOO_MANY_REQUESTS
                            || status == StatusCode::REQUEST_TIMEOUT
                        {
                            if attempt < self.max_request_attempts {
                                let delay = REQUEST_RETRY_BASE_DELAY_MS
                                    * (2u64).pow(attempt.saturating_sub(1) as u32);
                                sleep(Duration::from_millis(delay)).await;
                                continue;
                            }
                        }

                        return Err(anyhow!(
                            "{action} request failed: status={status} body={}",
                            truncate_error_body(&body)
                        ));
                    }

                    if status == StatusCode::NO_CONTENT {
                        return Ok(json!({}));
                    }

                    let payload: serde_json::Value = response
                        .json()
                        .await
                        .context(format!("{action} returned invalid JSON"))?;
                    return Ok(payload);
                }
                Err(err) => {
                    if attempt < self.max_request_attempts {
                        let delay = REQUEST_RETRY_BASE_DELAY_MS
                            * (2u64).pow(attempt.saturating_sub(1) as u32);
                        sleep(Duration::from_millis(delay)).await;
                        continue;
                    }
                    return Err(anyhow!(
                        "{action} request failed after {} attempts: {err}",
                        attempt
                    ));
                }
            }
        }
        Err(anyhow!(
            "{action} request failed after {} attempts",
            self.max_request_attempts
        ))
    }

    fn parse_drift_close_result(payload: serde_json::Value) -> Result<PerpResult> {
        let success = payload
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let closed_position = payload
            .get("closed_position")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let pnl_lamports = payload
            .get("pnl_lamports")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let tx_ref = payload
            .get("tx_ref")
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string);
        let error_message = payload
            .get("error_message")
            .and_then(|v| v.as_str())
            .map(std::string::ToString::to_string);

        if success {
            Ok(PerpResult {
                success,
                closed_position,
                pnl_lamports,
                tx_ref,
                error_message,
            })
        } else if tx_ref.is_some() || pnl_lamports != 0 || error_message.is_some() {
            Ok(PerpResult {
                success,
                closed_position,
                pnl_lamports,
                tx_ref,
                error_message,
            })
        } else {
            Err(anyhow!("drift close response missing status details"))
        }
    }
}

#[async_trait]
impl PerpAdapter for DriftPerpAdapter {
    async fn sell_short(&self, market_id: u16) -> Result<PerpResult> {
        if self.dry_run {
            return Ok(PerpResult {
                success: true,
                closed_position: true,
                pnl_lamports: 1_500,
                tx_ref: Some("drift-dry-run".to_string()),
                error_message: None,
            });
        }

        let close_endpoint = self
            .close_endpoint
            .as_deref()
            .ok_or_else(|| anyhow!("--perp-close-endpoint is required when using drift adapter"))?;

        let payload = json!({
            "market_id": market_id,
            "side": "short",
            "action": "close",
            "reduce_only": true,
        });

        let payload = self
            .request_json_with_retries("drift close", || {
                let request = self
                    .client
                    .post(close_endpoint)
                    .json(&payload)
                    .header("Content-Type", "application/json");
                self.auth_header(request)
            })
            .await?;

        let parsed = Self::parse_drift_close_result(payload)?;
        if parsed.success && parsed.closed_position {
            Ok(parsed)
        } else {
            Err(anyhow!(
                "perp close endpoint did not confirm closed position"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_drift_close_result_requires_status_or_reason() {
        let success = json!({
            "success": true,
            "closed_position": true,
            "pnl_lamports": 2_000,
            "tx_ref": "tx-123"
        });
        let parsed = DriftPerpAdapter::parse_drift_close_result(success).unwrap();
        assert!(parsed.success);
        assert!(parsed.closed_position);
        assert_eq!(parsed.pnl_lamports, 2_000);
        assert_eq!(parsed.tx_ref.as_deref(), Some("tx-123"));

        let partial_fail = json!({
            "success": false,
            "error_message": "denied"
        });
        let parsed_fail = DriftPerpAdapter::parse_drift_close_result(partial_fail).unwrap();
        assert!(!parsed_fail.success);

        let empty_fail = json!({});
        assert!(DriftPerpAdapter::parse_drift_close_result(empty_fail).is_err());
    }
}
