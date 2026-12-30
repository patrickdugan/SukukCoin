use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use reqwest::{redirect::Policy, Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sukukcoin_interfaces::{ExecutionContext, MarketId, StrategyAction};

use crate::adapters::{
    perp::PerpAdapter,
    swap::{SwapAdapter, SwapRequest},
};

const FUNDING_REQUEST_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ExecutionState {
    last_observed_market: MarketId,
    last_observed_unix_secs: i64,
    #[serde(default)]
    last_observed_by_market: BTreeMap<u16, i64>,
    last_cycle_unix_secs: i64,
    paused_until_unix: i64,
    cumulative_realized_pnl: i64,
    peak_cumulative_realized_pnl: i64,
    last_cycle_signature: Option<String>,
    last_funding_bps: i64,
    last_skip_reason: Option<String>,
}

#[derive(Clone)]
pub struct ExecutionConfig {
    pub interval_secs: u64,
    pub funding_threshold_bps: i64,
    pub swap_input_raw: u64,
    pub payout_threshold_lamports: u64,
    pub dry_run: bool,
    pub swap_slippage_bps: u16,
    pub min_swap_output_ratio_bps: u16,
    pub max_cycle_loss_lamports: i64,
    pub max_drawdown_lamports: i64,
    pub circuit_breaker_pause_secs: i64,
    pub max_funding_age_secs: i64,
    pub execution_state_path: String,
    pub wallet_public_key: Option<String>,
}

pub struct FundingSnapshotSource {
    client: Client,
    endpoint: String,
}

impl FundingSnapshotSource {
    pub fn new(endpoint: impl Into<String>) -> Self {
        let client = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(FUNDING_REQUEST_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            endpoint: endpoint.into(),
        }
    }

    fn parse_funding_payload(payload: &Value) -> Result<FundingSample> {
        let funding_bps = payload
            .get("funding_bps")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow!("funding payload missing valid i64 funding_bps"))?;
        let observed_unix_secs = payload
            .get("observed_unix_secs")
            .and_then(|v| v.as_i64())
            .filter(|ts| *ts > 0)
            .ok_or_else(|| anyhow!("funding payload missing valid positive observed_unix_secs"))?;
        Ok(FundingSample {
            market: MarketId::SolPerp,
            funding_bps,
            observed_unix_secs,
        })
    }
}

#[async_trait]
pub trait FundingSnapshotProvider {
    async fn fetch_latest(&self) -> Result<FundingSample>;
}

#[async_trait]
impl FundingSnapshotProvider for FundingSnapshotSource {
    async fn fetch_latest(&self) -> Result<FundingSample> {
        let response = self.client.get(&self.endpoint).send().await?;
        if response.status() != StatusCode::OK {
            return Err(anyhow!("funding endpoint returned {}", response.status()));
        }

        let payload: Value = response
            .json()
            .await
            .context("invalid funding payload format")?;
        Self::parse_funding_payload(&payload)
    }
}

pub struct Executor {
    cfg: ExecutionConfig,
    swap: Box<dyn SwapAdapter + Send + Sync>,
    perp: Box<dyn PerpAdapter + Send + Sync>,
    funding_source: Box<dyn FundingSnapshotProvider + Send + Sync>,
}

impl Executor {
    pub fn new(
        cfg: ExecutionConfig,
        swap: Box<dyn SwapAdapter + Send + Sync>,
        perp: Box<dyn PerpAdapter + Send + Sync>,
        funding_source: Box<dyn FundingSnapshotProvider + Send + Sync>,
    ) -> Self {
        Self {
            cfg,
            swap,
            perp,
            funding_source,
        }
    }

    pub async fn run_once(&self, reporter: &ExecutionReporter) -> Result<()> {
        if self.cfg.max_funding_age_secs < 0
            || self.cfg.max_cycle_loss_lamports < 0
            || self.cfg.max_drawdown_lamports < 0
            || self.cfg.circuit_breaker_pause_secs < 0
            || self.cfg.swap_slippage_bps > 10_000
        {
            return Err(anyhow!("invalid negative or out-of-range guardrail configuration"));
        }

        let mut state = self.load_state()?;
        let sample = self.funding_source.fetch_latest().await?;
        let now = now_unix();

        if state.paused_until_unix > now {
            return reporter
                .record_pause(sample.market, state.paused_until_unix.saturating_sub(now))
                .await;
        }

        let market_key = sample.market as u16;
        let last_market_ts = state
            .last_observed_by_market
            .get(&market_key)
            .copied()
            .or_else(|| {
                if sample.market == state.last_observed_market && state.last_observed_unix_secs > 0
                {
                    Some(state.last_observed_unix_secs)
                } else {
                    None
                }
            });
        if let Some(last_ts) = last_market_ts {
            if sample.observed_unix_secs <= last_ts {
                return reporter
                    .record_dedup(sample.market, sample.observed_unix_secs)
                    .await;
            }
        }

        if sample.observed_unix_secs <= 0 {
            return Err(anyhow!("funding sample timestamp must be positive"));
        }
        let sample_age = now
            .checked_sub(sample.observed_unix_secs)
            .ok_or_else(|| anyhow!("funding sample timestamp overflow"))?;
        if sample_age < 0 {
            return Err(anyhow!("funding sample timestamp is in the future"));
        }
        if sample_age > self.cfg.max_funding_age_secs {
            state.last_skip_reason = Some(format!("stale funding sample: {}s old", sample_age));
            state.last_observed_market = sample.market;
            state.last_observed_unix_secs = sample.observed_unix_secs;
            state
                .last_observed_by_market
                .insert(market_key, sample.observed_unix_secs);
            state.last_funding_bps = sample.funding_bps;
            self.save_state(&state)?;
            return Err(anyhow!("stale funding sample"));
        }

        if sample.funding_bps < self.cfg.funding_threshold_bps {
            state.last_observed_market = sample.market;
            state.last_observed_unix_secs = sample.observed_unix_secs;
            state
                .last_observed_by_market
                .insert(market_key, sample.observed_unix_secs);
            state.last_funding_bps = sample.funding_bps;
            state.last_skip_reason = Some("below threshold".to_string());
            self.save_state(&state)?;
            return Ok(());
        }

        let context = ExecutionContext {
            action: StrategyAction::BuySolFromSwap,
            market: sample.market,
            funding_bps: sample.funding_bps,
            dry_run: self.cfg.dry_run,
        };

        let min_output = self
            .safe_min_output_ratio(self.cfg.swap_input_raw, self.cfg.min_swap_output_ratio_bps)?;

        let swap_result = self
            .swap
            .buy_sol(SwapRequest {
                input_mint: String::new(),
                output_mint: String::new(),
                input_amount: self.cfg.swap_input_raw,
                slippage_bps: self.cfg.swap_slippage_bps,
                min_output_amount: Some(min_output),
                dry_run: self.cfg.dry_run,
                user_public_key: self.cfg.wallet_public_key.clone(),
                wrap_unwrap_sol: true,
            })
            .await
            .context("swap execution failed")?;

        if !swap_result.success {
            state.last_skip_reason = swap_result
                .error_message
                .or_else(|| Some("swap adapter returned success=false".to_string()));
            self.save_state(&state)?;
            return Err(anyhow!("swap failed"));
        }

        let perp_result = self
            .perp
            .sell_short(sample.market as u16)
            .await
            .context("perp close failed")?;

        if !perp_result.success {
            state.last_skip_reason = perp_result
                .error_message
                .or_else(|| Some("perp adapter returned success=false".to_string()));
            self.save_state(&state)?;
            return Err(anyhow!("perp close failed"));
        }

        let total_swap_input = swap_result
            .input_amount
            .saturating_add(swap_result.fee_lamports);
        let realized_pnl = i128::from(swap_result.output_amount)
            .saturating_sub(i128::from(total_swap_input))
            .saturating_add(i128::from(perp_result.pnl_lamports));
        let realized_pnl = saturating_i128_to_i64(realized_pnl);

        let guardrail_trigger = self.apply_guardrails(&mut state, realized_pnl, now);

        state.last_observed_unix_secs = sample.observed_unix_secs;
        state
            .last_observed_by_market
            .insert(market_key, sample.observed_unix_secs);
        state.last_cycle_unix_secs = now;
        state.last_observed_market = sample.market;
        state.last_funding_bps = sample.funding_bps;
        let swap_tx_ref = swap_result.tx_ref.clone().unwrap_or_default();
        let perp_tx_ref = perp_result.tx_ref.clone().unwrap_or_default();
        state.last_cycle_signature = Some(format!("swap={swap_tx_ref};perp={perp_tx_ref}"));
        state.last_skip_reason = None;

        self.save_state(&state)?;

        reporter
            .record_cycle(
                context,
                swap_result.clone(),
                perp_result.clone(),
                realized_pnl,
                self.cfg.payout_threshold_lamports,
                state.peak_cumulative_realized_pnl,
                state.cumulative_realized_pnl,
            )
            .await?;
        if let Some(reason) = guardrail_trigger {
            reporter
                .record_guardrail(
                    sample.market,
                    reason,
                    state.paused_until_unix.saturating_sub(now),
                )
                .await?;
        }

        Ok(())
    }

    fn apply_guardrails(
        &self,
        state: &mut ExecutionState,
        realized_pnl: i64,
        now: i64,
    ) -> Option<String> {
        state.cumulative_realized_pnl = state.cumulative_realized_pnl.saturating_add(realized_pnl);

        if state.cumulative_realized_pnl > state.peak_cumulative_realized_pnl {
            state.peak_cumulative_realized_pnl = state.cumulative_realized_pnl;
        }

        let cycle_loss_exceeded =
            realized_pnl < 0 && realized_pnl.saturating_abs() > self.cfg.max_cycle_loss_lamports;
        let drawdown_exceeded = (state
            .peak_cumulative_realized_pnl
            .saturating_sub(state.cumulative_realized_pnl))
            > self.cfg.max_drawdown_lamports;
        if cycle_loss_exceeded || drawdown_exceeded {
            state.paused_until_unix =
                now.saturating_add(self.cfg.circuit_breaker_pause_secs.max(0));
        }

        match (cycle_loss_exceeded, drawdown_exceeded) {
            (true, true) => Some("max_cycle_loss + max_drawdown breach".to_string()),
            (true, false) => Some("max_cycle_loss breach".to_string()),
            (false, true) => Some("max_drawdown breach".to_string()),
            _ => None,
        }
    }

    fn safe_min_output_ratio(&self, input_amount: u64, ratio_bps: u16) -> Result<u64> {
        if ratio_bps > 10_000 {
            return Err(anyhow!("min_swap_output_ratio_bps must be <= 10_000"));
        }
        let min_output = (u128::from(input_amount).saturating_mul(u128::from(ratio_bps)))
            .checked_div(10_000)
            .ok_or_else(|| anyhow!("overflow calculating min_output"))?;
        Ok(u64::try_from(min_output).unwrap_or(u64::MAX))
    }

    fn load_state(&self) -> Result<ExecutionState> {
        match fs::read_to_string(&self.cfg.execution_state_path) {
            Ok(data) => serde_json::from_str(&data).context("invalid execution-state file format"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ExecutionState::default()),
            Err(err) => Err(err.into()),
        }
    }

    fn save_state(&self, state: &ExecutionState) -> Result<()> {
        let payload = serde_json::to_string_pretty(state).context("failed to serialize state")?;
        let target = PathBuf::from(&self.cfg.execution_state_path);
        let tmp_name = format!(
            "{}.tmp.{}",
            self.cfg.execution_state_path,
            std::process::id()
        );
        let tmp_path = PathBuf::from(&tmp_name);
        {
            let mut file = fs::File::create(&tmp_path)
                .with_context(|| format!("failed to open temp state file {}", tmp_name))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
            }
            file.write_all(payload.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, &target).with_context(|| {
            let _ = fs::remove_file(&tmp_path);
            format!(
                "failed to atomically replace {}",
                self.cfg.execution_state_path
            )
        })?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FundingSample {
    pub market: MarketId,
    pub funding_bps: i64,
    pub observed_unix_secs: i64,
}

pub struct ExecutionReporter;

impl ExecutionReporter {
    pub fn new() -> Self {
        Self
    }

    pub async fn record_cycle(
        &self,
        context: ExecutionContext,
        swap: sukukcoin_interfaces::SwapResult,
        perp: sukukcoin_interfaces::PerpResult,
        realized_pnl: i64,
        payout_threshold: u64,
        peak_pnl: i64,
        cumulative_pnl: i64,
    ) -> Result<()> {
        let drawdown = if peak_pnl > cumulative_pnl {
            peak_pnl - cumulative_pnl
        } else {
            0
        };
        println!(
            "cycle_complete market={:?} funding_bps={} dry_run={} swap_ok={} perp_ok={} realized_pnl={} cumulative_pnl={} drawdown={}",
            context.market,
            context.funding_bps,
            context.dry_run,
            swap.success,
            perp.success,
            realized_pnl,
            cumulative_pnl,
            drawdown
        );

        if realized_pnl > i64::try_from(payout_threshold).unwrap_or(i64::MAX) {
            println!("payout_threshold crossed; payout workflow can be triggered.");
        }
        Ok(())
    }

    pub async fn record_guardrail(
        &self,
        market: MarketId,
        reason: String,
        remaining_pause_secs: i64,
    ) -> Result<()> {
        println!(
            "guardrail_trigger market={:?} reason={} pause_for={}s",
            market, reason, remaining_pause_secs
        );
        Ok(())
    }

    pub async fn record_pause(&self, market: MarketId, remaining_secs: i64) -> Result<()> {
        println!(
            "execution paused for market {:?}: {}s remaining",
            market, remaining_secs
        );
        Ok(())
    }

    pub async fn record_dedup(&self, market: MarketId, observed: i64) -> Result<()> {
        println!(
            "skipped duplicate funding observation: market={:?} observed={}",
            market, observed
        );
        Ok(())
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn saturating_i128_to_i64(value: i128) -> i64 {
    match i64::try_from(value) {
        Ok(v) => v,
        Err(_) if value.is_negative() => i64::MIN,
        Err(_) => i64::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    struct RecordingSwapAdapter {
        calls: Arc<AtomicUsize>,
        result: sukukcoin_interfaces::SwapResult,
    }

    struct RecordingPerpAdapter {
        calls: Arc<AtomicUsize>,
        result: sukukcoin_interfaces::PerpResult,
    }

    #[async_trait]
    impl crate::adapters::swap::SwapAdapter for RecordingSwapAdapter {
        async fn buy_sol(
            &self,
            _request: crate::adapters::swap::SwapRequest,
        ) -> Result<sukukcoin_interfaces::SwapResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.result.clone())
        }
    }

    #[async_trait]
    impl crate::adapters::perp::PerpAdapter for RecordingPerpAdapter {
        async fn sell_short(&self, _market_id: u16) -> Result<sukukcoin_interfaces::PerpResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.result.clone())
        }
    }

    fn failed_swap_result() -> sukukcoin_interfaces::SwapResult {
        sukukcoin_interfaces::SwapResult {
            success: false,
            input_amount: 0,
            output_amount: 0,
            fee_lamports: 0,
            tx_ref: None,
            error_message: Some("no-op".to_string()),
        }
    }

    fn failed_perp_result() -> sukukcoin_interfaces::PerpResult {
        sukukcoin_interfaces::PerpResult {
            success: false,
            closed_position: false,
            pnl_lamports: 0,
            tx_ref: None,
            error_message: Some("no-op".to_string()),
        }
    }

    #[derive(Clone)]
    struct ReplayFundingProvider {
        queue: Arc<Mutex<VecDeque<FundingSample>>>,
    }

    impl ReplayFundingProvider {
        fn new(samples: Vec<FundingSample>) -> Self {
            Self {
                queue: Arc::new(Mutex::new(VecDeque::from(samples))),
            }
        }
    }

    #[async_trait]
    impl FundingSnapshotProvider for ReplayFundingProvider {
        async fn fetch_latest(&self) -> Result<FundingSample> {
            let mut lock = self
                .queue
                .lock()
                .map_err(|err| anyhow!("funding provider lock poisoned: {err}"))?;
            lock.pop_front()
                .ok_or_else(|| anyhow!("no more funding samples"))
        }
    }

    fn test_exec_config(state_path: String) -> ExecutionConfig {
        ExecutionConfig {
            interval_secs: 30,
            funding_threshold_bps: 12,
            swap_input_raw: 100_000_000,
            payout_threshold_lamports: 100_000,
            dry_run: true,
            swap_slippage_bps: 80,
            min_swap_output_ratio_bps: 9500,
            max_cycle_loss_lamports: 50_000,
            max_drawdown_lamports: 100_000,
            circuit_breaker_pause_secs: 600,
            max_funding_age_secs: 120,
            execution_state_path: state_path,
            wallet_public_key: None,
        }
    }

    fn mk_state_path(prefix: &str) -> String {
        let mut path = std::env::temp_dir();
        let pid = std::process::id();
        let marker = format!("{prefix}-{pid}-{}.json", now_unix());
        path.push(marker);
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn executor_above_threshold_runs_cycle() {
        let state_path = mk_state_path("executor-positive");
        let cfg = test_exec_config(state_path.clone());
        let swap_calls = Arc::new(AtomicUsize::new(0));
        let perp_calls = Arc::new(AtomicUsize::new(0));
        let swap = RecordingSwapAdapter {
            calls: swap_calls.clone(),
            result: sukukcoin_interfaces::SwapResult {
                success: true,
                input_amount: 100_000_000,
                output_amount: 100_000_000,
                fee_lamports: 1_000,
                tx_ref: Some("mock-swap".to_string()),
                error_message: None,
            },
        };
        let perp = RecordingPerpAdapter {
            calls: perp_calls.clone(),
            result: sukukcoin_interfaces::PerpResult {
                success: true,
                closed_position: true,
                pnl_lamports: 2_000,
                tx_ref: Some("mock-perp".to_string()),
                error_message: None,
            },
        };

        let now = now_unix();
        let sample = FundingSample {
            market: MarketId::SolPerp,
            funding_bps: 20,
            observed_unix_secs: now - 1,
        };
        let provider = ReplayFundingProvider::new(vec![sample]);

        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        executor.run_once(&reporter).await.unwrap();

        assert_eq!(swap_calls.load(Ordering::SeqCst), 1, "swap should run");
        assert_eq!(
            perp_calls.load(Ordering::SeqCst),
            1,
            "perp close should run"
        );
        let payload = std::fs::read_to_string(state_path).unwrap();
        let state: ExecutionState = serde_json::from_str(&payload).unwrap();
        assert_eq!(state.last_funding_bps, 20);
        assert!(state.last_skip_reason.is_none());
        assert_eq!(
            state.last_cycle_signature.unwrap_or_default(),
            "swap=mock-swap;perp=mock-perp"
        );
    }

    #[tokio::test]
    async fn executor_below_threshold_skips_and_stores_skip_reason() {
        let state_path = mk_state_path("executor-below");
        let cfg = test_exec_config(state_path.clone());
        let swap_calls = Arc::new(AtomicUsize::new(0));
        let perp_calls = Arc::new(AtomicUsize::new(0));
        let swap = RecordingSwapAdapter {
            calls: swap_calls.clone(),
            result: failed_swap_result(),
        };
        let perp = RecordingPerpAdapter {
            calls: perp_calls.clone(),
            result: failed_perp_result(),
        };

        let now = now_unix();
        let sample = FundingSample {
            market: MarketId::SolPerp,
            funding_bps: 5,
            observed_unix_secs: now - 1,
        };
        let provider = ReplayFundingProvider::new(vec![sample]);
        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        executor.run_once(&reporter).await.unwrap();

        assert_eq!(
            swap_calls.load(Ordering::SeqCst),
            0,
            "below-threshold should not run swap"
        );
        assert_eq!(
            perp_calls.load(Ordering::SeqCst),
            0,
            "below-threshold should not run perp"
        );
        let payload = std::fs::read_to_string(state_path).unwrap();
        let state: ExecutionState = serde_json::from_str(&payload).unwrap();
        assert_eq!(state.last_funding_bps, 5);
        assert_eq!(state.last_skip_reason.as_deref(), Some("below threshold"));
    }

    #[tokio::test]
    async fn executor_stale_sample_returns_error_and_persists() {
        let state_path = mk_state_path("executor-stale");
        let cfg = test_exec_config(state_path.clone());
        let swap = RecordingSwapAdapter {
            calls: Arc::new(AtomicUsize::new(0)),
            result: failed_swap_result(),
        };
        let perp = RecordingPerpAdapter {
            calls: Arc::new(AtomicUsize::new(0)),
            result: failed_perp_result(),
        };
        let now = now_unix();
        let stale_sample = FundingSample {
            market: MarketId::SolPerp,
            funding_bps: 50,
            observed_unix_secs: now - 181,
        };
        let provider = ReplayFundingProvider::new(vec![stale_sample]);
        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        let err = executor.run_once(&reporter).await.unwrap_err();
        assert!(err.to_string().contains("stale funding sample"));

        let payload = std::fs::read_to_string(state_path).unwrap();
        let state: ExecutionState = serde_json::from_str(&payload).unwrap();
        assert_eq!(state.last_funding_bps, 50);
        assert!(state
            .last_skip_reason
            .as_ref()
            .map(|s| s.contains("stale funding sample"))
            .unwrap_or(false));
    }

    #[tokio::test]
    async fn executor_duplicate_observation_is_skipped_as_replay_protection() {
        let state_path = mk_state_path("executor-duplicate");
        let cfg = test_exec_config(state_path.clone());
        let swap_calls = Arc::new(AtomicUsize::new(0));
        let perp_calls = Arc::new(AtomicUsize::new(0));
        let swap = RecordingSwapAdapter {
            calls: swap_calls.clone(),
            result: sukukcoin_interfaces::SwapResult {
                success: true,
                input_amount: 100_000_000,
                output_amount: 100_000_000,
                fee_lamports: 1_000,
                tx_ref: Some("mock-swap".to_string()),
                error_message: None,
            },
        };
        let perp = RecordingPerpAdapter {
            calls: perp_calls.clone(),
            result: sukukcoin_interfaces::PerpResult {
                success: true,
                closed_position: true,
                pnl_lamports: 2_000,
                tx_ref: Some("mock-perp".to_string()),
                error_message: None,
            },
        };

        let now = now_unix();
        let sample = FundingSample {
            market: MarketId::SolPerp,
            funding_bps: 20,
            observed_unix_secs: now - 1,
        };
        let provider = ReplayFundingProvider::new(vec![sample.clone(), sample]);
        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        executor.run_once(&reporter).await.unwrap();
        executor.run_once(&reporter).await.unwrap();

        assert_eq!(
            swap_calls.load(Ordering::SeqCst),
            1,
            "duplicate observation should be skipped"
        );
        assert_eq!(
            perp_calls.load(Ordering::SeqCst),
            1,
            "duplicate observation should be skipped"
        );
    }

    #[tokio::test]
    async fn executor_same_observation_for_different_market_is_not_treated_as_replay() {
        let state_path = mk_state_path("executor-market-key");
        let cfg = test_exec_config(state_path);
        let swap_calls = Arc::new(AtomicUsize::new(0));
        let perp_calls = Arc::new(AtomicUsize::new(0));
        let swap = RecordingSwapAdapter {
            calls: swap_calls.clone(),
            result: sukukcoin_interfaces::SwapResult {
                success: true,
                input_amount: 100_000_000,
                output_amount: 100_000_000,
                fee_lamports: 1_000,
                tx_ref: Some("mock-swap".to_string()),
                error_message: None,
            },
        };
        let perp = RecordingPerpAdapter {
            calls: perp_calls.clone(),
            result: sukukcoin_interfaces::PerpResult {
                success: true,
                closed_position: true,
                pnl_lamports: 2_000,
                tx_ref: Some("mock-perp".to_string()),
                error_message: None,
            },
        };

        let now = now_unix();
        let same_time = now - 1;
        let first = FundingSample {
            market: MarketId::SolPerp,
            funding_bps: 20,
            observed_unix_secs: same_time,
        };
        let second = FundingSample {
            market: MarketId::Unknown,
            funding_bps: 20,
            observed_unix_secs: same_time,
        };
        let provider = ReplayFundingProvider::new(vec![first, second]);
        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        executor.run_once(&reporter).await.unwrap();
        executor.run_once(&reporter).await.unwrap();

        assert_eq!(
            swap_calls.load(Ordering::SeqCst),
            2,
            "different market should bypass replay check"
        );
        assert_eq!(
            perp_calls.load(Ordering::SeqCst),
            2,
            "different market should bypass replay check"
        );
    }

    #[tokio::test]
    async fn executor_blocks_alternating_market_replay() {
        let state_path = mk_state_path("executor-alt-replay");
        let cfg = test_exec_config(state_path.clone());
        let swap_calls = Arc::new(AtomicUsize::new(0));
        let perp_calls = Arc::new(AtomicUsize::new(0));
        let swap = RecordingSwapAdapter {
            calls: swap_calls.clone(),
            result: sukukcoin_interfaces::SwapResult {
                success: true,
                input_amount: 100_000_000,
                output_amount: 100_000_000,
                fee_lamports: 1_000,
                tx_ref: Some("mock-swap".to_string()),
                error_message: None,
            },
        };
        let perp = RecordingPerpAdapter {
            calls: perp_calls.clone(),
            result: sukukcoin_interfaces::PerpResult {
                success: true,
                closed_position: true,
                pnl_lamports: 2_000,
                tx_ref: Some("mock-perp".to_string()),
                error_message: None,
            },
        };

        let same_time = now_unix() - 1;
        let samples = vec![
            FundingSample {
                market: MarketId::SolPerp,
                funding_bps: 20,
                observed_unix_secs: same_time,
            },
            FundingSample {
                market: MarketId::Unknown,
                funding_bps: 20,
                observed_unix_secs: same_time,
            },
            // Replay of SolPerp at the same timestamp after switching markets must be blocked!
            FundingSample {
                market: MarketId::SolPerp,
                funding_bps: 20,
                observed_unix_secs: same_time,
            },
        ];
        let provider = ReplayFundingProvider::new(samples);
        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        executor.run_once(&reporter).await.unwrap();
        executor.run_once(&reporter).await.unwrap();
        executor.run_once(&reporter).await.unwrap();

        assert_eq!(swap_calls.load(Ordering::SeqCst), 2);
        assert_eq!(perp_calls.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_file(state_path);
    }

    #[test]
    fn funding_payload_rejects_missing_or_non_positive_fields() {
        assert!(FundingSnapshotSource::parse_funding_payload(&serde_json::json!({})).is_err());
        assert!(FundingSnapshotSource::parse_funding_payload(
            &serde_json::json!({"funding_bps": 12, "observed_unix_secs": 0})
        )
        .is_err());
        assert!(FundingSnapshotSource::parse_funding_payload(
            &serde_json::json!({"funding_bps": 12, "observed_unix_secs": -5})
        )
        .is_err());
        let ok = FundingSnapshotSource::parse_funding_payload(
            &serde_json::json!({"funding_bps": 25, "observed_unix_secs": 1_700_000_000}),
        )
        .unwrap();
        assert_eq!(ok.funding_bps, 25);
        assert_eq!(ok.observed_unix_secs, 1_700_000_000);
    }

    #[tokio::test]
    async fn executor_rejects_negative_guardrails() {
        let state_path = mk_state_path("executor-neg-guard");
        let mut cfg = test_exec_config(state_path);
        cfg.max_drawdown_lamports = -1;
        let swap = RecordingSwapAdapter {
            calls: Arc::new(AtomicUsize::new(0)),
            result: failed_swap_result(),
        };
        let perp = RecordingPerpAdapter {
            calls: Arc::new(AtomicUsize::new(0)),
            result: failed_perp_result(),
        };
        let provider = ReplayFundingProvider::new(vec![]);
        let executor = Executor::new(cfg, Box::new(swap), Box::new(perp), Box::new(provider));
        let reporter = ExecutionReporter::new();
        assert!(executor.run_once(&reporter).await.is_err());
    }
}
