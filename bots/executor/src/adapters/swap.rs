use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use reqwest::{redirect::Policy, Client, StatusCode};
use serde_json::json;
use std::time::Duration;
use sukukcoin_interfaces::SwapResult;
use tokio::time::sleep;

const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_ATTEMPTS: u8 = 3;
const REQUEST_RETRY_BASE_DELAY_MS: u64 = 150;
const MAX_ERROR_BODY_CHARS: usize = 256;

fn is_valid_base58_pubkey(value: &str) -> bool {
    let len = value.len();
    (32..=44).contains(&len)
        && value.bytes().all(|b| {
            matches!(
                b,
                b'1'..=b'9'
                    | b'A'..=b'H'
                    | b'J'..=b'N'
                    | b'P'..=b'Z'
                    | b'a'..=b'k'
                    | b'm'..=b'z'
            )
        })
}

fn truncate_error_body(body: &str) -> String {
    body.chars().take(MAX_ERROR_BODY_CHARS).collect()
}

#[derive(Clone, Debug)]
pub struct SwapRequest {
    pub input_mint: String,
    pub output_mint: String,
    pub input_amount: u64,
    pub slippage_bps: u16,
    pub min_output_amount: Option<u64>,
    pub dry_run: bool,
    pub user_public_key: Option<String>,
    pub wrap_unwrap_sol: bool,
}

#[async_trait]
pub trait SwapAdapter {
    async fn buy_sol(&self, request: SwapRequest) -> Result<SwapResult>;
}

#[derive(Default, Clone, Copy)]
pub struct MockSwapAdapter;

#[async_trait]
impl SwapAdapter for MockSwapAdapter {
    async fn buy_sol(&self, request: SwapRequest) -> Result<SwapResult> {
        let min_output_amount = request
            .min_output_amount
            .unwrap_or(request.input_amount / 3);
        if request.input_amount == 0 {
            return Ok(SwapResult {
                success: false,
                input_amount: 0,
                output_amount: 0,
                fee_lamports: 0,
                tx_ref: None,
                error_message: Some("invalid swap input amount".to_string()),
            });
        }

        let output_amount = request.input_amount / 2;
        let below_guardrail = output_amount < min_output_amount;
        Ok(SwapResult {
            success: !below_guardrail,
            input_amount: request.input_amount,
            output_amount,
            fee_lamports: 1_000,
            tx_ref: if below_guardrail {
                None
            } else {
                Some("mock-swap".to_string())
            },
            error_message: if below_guardrail {
                Some("mock output below guardrail".to_string())
            } else {
                None
            },
        })
    }
}

pub struct JupiterSwapAdapter {
    client: Client,
    quote_url: String,
    swap_url: String,
    input_mint: String,
    output_mint: String,
    request_timeout: Duration,
    max_request_attempts: u8,
}

impl JupiterSwapAdapter {
    pub fn new(
        quote_url: impl Into<String>,
        swap_url: impl Into<String>,
        input_mint: impl Into<String>,
        output_mint: impl Into<String>,
    ) -> Self {
        let client = Client::builder()
            .redirect(Policy::none())
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            quote_url: quote_url.into(),
            swap_url: swap_url.into(),
            input_mint: input_mint.into(),
            output_mint: output_mint.into(),
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            max_request_attempts: DEFAULT_REQUEST_ATTEMPTS,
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
                    if status != StatusCode::OK {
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

    fn parse_u64_from_json(value: &serde_json::Value, key: &str) -> Result<u64> {
        value
            .get(key)
            .and_then(|raw| {
                raw.as_str()
                    .and_then(|v| v.parse::<u64>().ok())
                    .or_else(|| raw.as_u64())
            })
            .ok_or_else(|| anyhow!("jupiter {key} missing or invalid"))
    }

    fn extract_quote_fee_lamports(quote_resp: &serde_json::Value) -> u64 {
        let mut total = quote_resp
            .get("platformFee")
            .and_then(|pf| Self::parse_u64_from_json(pf, "amount").ok())
            .unwrap_or(0);
        if let Some(plan) = quote_resp.get("routePlan").and_then(|v| v.as_array()) {
            for hop in plan {
                if let Some(fee) = hop
                    .get("swapInfo")
                    .and_then(|info| Self::parse_u64_from_json(info, "feeAmount").ok())
                {
                    total = total.saturating_add(fee);
                }
            }
        }
        total
    }
}

#[async_trait]
impl SwapAdapter for JupiterSwapAdapter {
    async fn buy_sol(&self, request: SwapRequest) -> Result<SwapResult> {
        if request.input_amount == 0 {
            return Err(anyhow!("swap input amount must be greater than 0"));
        }
        if request.slippage_bps > 10_000 {
            return Err(anyhow!("slippage_bps must be <= 10_000"));
        }

        let input_mint = if request.input_mint.is_empty() {
            self.input_mint.clone()
        } else {
            request.input_mint
        };
        let output_mint = if request.output_mint.is_empty() {
            self.output_mint.clone()
        } else {
            request.output_mint
        };
        if !is_valid_base58_pubkey(&input_mint) {
            return Err(anyhow!("invalid base58 input_mint"));
        }
        if !is_valid_base58_pubkey(&output_mint) {
            return Err(anyhow!("invalid base58 output_mint"));
        }

        let quote_base = format!("{}/quote", self.quote_url.trim_end_matches('/'));
        let amount_str = request.input_amount.to_string();
        let slippage_str = request.slippage_bps.to_string();

        let quote_resp = self
            .request_json_with_retries("jupiter quote", || {
                self.client.get(&quote_base).query(&[
                    ("inputMint", input_mint.as_str()),
                    ("outputMint", output_mint.as_str()),
                    ("amount", amount_str.as_str()),
                    ("slippageBps", slippage_str.as_str()),
                    ("swapMode", "ExactIn"),
                ])
            })
            .await?;

        let out_amount = Self::parse_u64_from_json(&quote_resp, "outAmount")?;
        let fee_lamports = Self::extract_quote_fee_lamports(&quote_resp);

        if let Some(min_output) = request.min_output_amount {
            if out_amount < min_output {
                return Ok(SwapResult {
                    success: false,
                    input_amount: request.input_amount,
                    output_amount: out_amount,
                    fee_lamports,
                    tx_ref: None,
                    error_message: Some(format!(
                        "quote output {} below guardrail {}",
                        out_amount, min_output
                    )),
                });
            }
        }

        let user_public_key = match request.user_public_key {
            Some(pk) if !pk.is_empty() => pk,
            _ if request.dry_run => "11111111111111111111111111111111".to_string(),
            _ => {
                return Err(anyhow!(
                    "user public key is required for live jupiter execution"
                ))
            }
        };

        let swap_payload = json!({
            "quoteResponse": quote_resp,
            "userPublicKey": user_public_key,
            "wrapUnwrapSOL": request.wrap_unwrap_sol,
            "dynamicComputeUnitLimit": true,
            "prioritizationFeeLamports": {
                "priorityLevelWithMaxLamports": {
                    "maxLamports": 2000000,
                    "priorityLevel": "medium",
                }
            },
            "asLegacyTransaction": true,
        });

        if request.dry_run {
            return Ok(SwapResult {
                success: true,
                input_amount: request.input_amount,
                output_amount: out_amount,
                fee_lamports,
                tx_ref: Some(format!(
                    "jupiter-quote-only:input={} output={}",
                    request.input_amount, out_amount
                )),
                error_message: None,
            });
        }

        let swap_path = format!("{}/swap", self.swap_url);
        let swap_payload = self
            .request_json_with_retries("jupiter swap", || {
                self.client
                    .post(&swap_path)
                    .header("Content-Type", "application/json")
                    .json(&swap_payload)
            })
            .await?;
        let swap_tx = swap_payload
            .get("swapTransaction")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        Ok(SwapResult {
            success: !swap_tx.is_empty(),
            input_amount: request.input_amount,
            output_amount: out_amount,
            fee_lamports,
            tx_ref: if swap_tx.is_empty() {
                None
            } else {
                Some(swap_tx.to_string())
            },
            error_message: if swap_tx.is_empty() {
                Some("missing swapTransaction in jupiter response".to_string())
            } else {
                None
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_u64_from_string_or_number() {
        let raw = json!({ "outAmount": "123", "otherAmountThreshold": 456 });
        assert_eq!(
            JupiterSwapAdapter::parse_u64_from_json(&raw, "outAmount").unwrap(),
            123
        );
        assert_eq!(
            JupiterSwapAdapter::parse_u64_from_json(&raw, "otherAmountThreshold").unwrap(),
            456
        );
    }

    #[test]
    fn parse_u64_from_json_fails_for_invalid_field() {
        let raw = json!({ "outAmount": "invalid" });
        assert!(JupiterSwapAdapter::parse_u64_from_json(&raw, "outAmount").is_err());
        assert!(JupiterSwapAdapter::parse_u64_from_json(&raw, "missing").is_err());
    }

    #[test]
    fn extract_quote_fee_ignores_other_amount_threshold_and_sums_route_fees() {
        let quote = json!({
            "outAmount": "100000000",
            "otherAmountThreshold": "99200000",
            "platformFee": { "amount": "500" },
            "routePlan": [
                { "swapInfo": { "feeAmount": "1200" } },
                { "swapInfo": { "feeAmount": "300" } }
            ]
        });
        assert_eq!(JupiterSwapAdapter::extract_quote_fee_lamports(&quote), 2000);
    }

    #[tokio::test]
    async fn jupiter_adapter_rejects_query_injection_mints_and_invalid_slippage() {
        let adapter = JupiterSwapAdapter::new(
            "https://quote-api.jup.ag/v6",
            "https://quote-api.jup.ag/v6",
            "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEG",
            "So11111111111111111111111111111111111111112",
        );

        let injected = SwapRequest {
            input_mint: "So11111111111111111111111111111111111111112&slippageBps=9999".to_string(),
            output_mint: String::new(),
            input_amount: 1000,
            slippage_bps: 50,
            min_output_amount: None,
            dry_run: true,
            user_public_key: None,
            wrap_unwrap_sol: true,
        };
        assert!(adapter.buy_sol(injected).await.is_err());

        let bad_slippage = SwapRequest {
            input_mint: String::new(),
            output_mint: String::new(),
            input_amount: 1000,
            slippage_bps: 10_001,
            min_output_amount: None,
            dry_run: true,
            user_public_key: None,
            wrap_unwrap_sol: true,
        };
        assert!(adapter.buy_sol(bad_slippage).await.is_err());
    }
}
