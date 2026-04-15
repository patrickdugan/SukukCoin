use std::time::Duration;

use anyhow::{anyhow, Result};
use clap::Parser;
use tokio::time::sleep;

use config::ExecutorConfig;
use runner::{ExecutionConfig, ExecutionReporter, Executor, FundingSnapshotSource};

mod adapters;
mod config;
mod runner;

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = ExecutorConfig::parse();
    if cfg.strategy_program.trim().is_empty() || cfg.strategy_state.trim().is_empty() {
        return Err(anyhow!(
            "--strategy-program and --strategy-state are required"
        ));
    }

    let swap_adapter: Box<dyn adapters::swap::SwapAdapter + Send + Sync> =
        match cfg.swap_adapter.as_str() {
            "jupiter" => Box::new(adapters::swap::JupiterSwapAdapter::new(
                cfg.jupiter_quote_url.clone(),
                cfg.jupiter_swap_url.clone(),
                cfg.swap_input_mint.clone(),
                cfg.swap_output_mint.clone(),
            )),
            "mock" => Box::new(adapters::swap::MockSwapAdapter::default()),
            other => {
                return Err(anyhow!(
                    "unsupported swap adapter: {other}. use --swap-adapter mock|jupiter"
                ))
            }
        };

    let perp_adapter: Box<dyn adapters::perp::PerpAdapter + Send + Sync> =
        match cfg.perp_adapter.as_str() {
            "drift" => {
                let endpoint = if cfg.dry_run {
                    None
                } else {
                    Some(cfg.perp_close_endpoint.clone().ok_or_else(|| {
                        anyhow!("--perp-close-endpoint required for drift adapter")
                    })?)
                };
                Box::new(adapters::perp::DriftPerpAdapter::new(
                    endpoint,
                    cfg.perp_api_token.clone(),
                    cfg.dry_run,
                ))
            }
            "mock" => Box::new(adapters::perp::MockPerpAdapter::default()),
            other => {
                return Err(anyhow!(
                    "unsupported perp adapter: {other}. use --perp-adapter mock|drift"
                ))
            }
        };

    if cfg.swap_adapter == "jupiter" && cfg.wallet_public_key.is_none() {
        println!(
            "warning: swap wallet public key not set; jupiter dry-run mode is still supported"
        );
    }

    let execution_cfg = ExecutionConfig {
        interval_secs: cfg.interval_secs,
        funding_threshold_bps: cfg.funding_threshold_bps,
        swap_input_raw: cfg.swap_input_raw,
        payout_threshold_lamports: cfg.payout_threshold_lamports,
        dry_run: cfg.dry_run,
        swap_slippage_bps: cfg.swap_slippage_bps,
        min_swap_output_ratio_bps: cfg.min_swap_output_ratio_bps,
        max_cycle_loss_lamports: cfg.max_cycle_loss_lamports,
        max_drawdown_lamports: cfg.max_drawdown_lamports,
        circuit_breaker_pause_secs: cfg.circuit_breaker_pause_secs,
        max_funding_age_secs: cfg.max_funding_age_secs,
        execution_state_path: cfg.execution_state_path,
        wallet_public_key: cfg.wallet_public_key,
    };
    let reporter = ExecutionReporter::new();
    let funding_feed = cfg.funding_feed.clone();
    let executor = Executor::new(
        execution_cfg,
        swap_adapter,
        perp_adapter,
        Box::new(FundingSnapshotSource::new(cfg.funding_feed)),
    );

    println!(
        "running SukukCoin executor: market_id={} feed={} threshold_bps={} dry_run={}",
        cfg.market_id, funding_feed, cfg.funding_threshold_bps, cfg.dry_run
    );
    let mut cycles_run = 0u64;
    loop {
        if let Err(err) = executor.run_once(&reporter).await {
            eprintln!("executor error: {err}");
        }

        cycles_run = cycles_run.saturating_add(1);
        if cfg.max_cycles > 0 && cycles_run >= cfg.max_cycles {
            break;
        }
        sleep(Duration::from_secs(cfg.interval_secs)).await;
    }

    println!("executor finished after {cycles_run} cycle(s)");
    Ok(())
}
