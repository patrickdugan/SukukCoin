use clap::Parser;

#[derive(Debug, Clone, Parser)]
#[command(author, version, about)]
pub struct ExecutorConfig {
    /// Solana RPC endpoint.
    #[arg(long, default_value = "https://api.devnet.solana.com")]
    pub rpc_url: String,

    /// Funding feed endpoint returning {"funding_bps": 42, "observed_unix_secs": 12345}.
    #[arg(long, default_value = "https://example.com/funding")]
    pub funding_feed: String,

    /// Poll every N seconds.
    #[arg(long, default_value_t = 30)]
    pub interval_secs: u64,

    /// Maximum number of execution cycles to run before exiting. Set to 0 to run indefinitely.
    #[arg(long, default_value_t = 0)]
    pub max_cycles: u64,

    /// Minimum positive funding (bps) before firing a cycle.
    #[arg(long, default_value_t = 12)]
    pub funding_threshold_bps: i64,

    /// Maximum observed age of a funding sample before rejecting it.
    #[arg(long, default_value_t = 120)]
    pub max_funding_age_secs: i64,

    /// Minimum realized profit before executing payout.
    #[arg(long, default_value_t = 100_000)]
    pub payout_threshold_lamports: u64,

    /// Optional market identifier.
    #[arg(long, default_value_t = 1)]
    pub market_id: u16,

    /// Offchain swap size in USDC-like units.
    #[arg(long, default_value_t = 100_000_000)]
    pub swap_input_raw: u64,

    /// If true, do not call external APIs or on-chain transactions.
    #[arg(long)]
    pub dry_run: bool,

    /// Swap adapter to use: mock | jupiter.
    #[arg(long, default_value = "mock")]
    pub swap_adapter: String,

    /// Perp adapter to use: mock | drift.
    #[arg(long, default_value = "mock")]
    pub perp_adapter: String,

    /// Swap input mint in base58 (USDC mainnet by default).
    #[arg(long, default_value = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEG")]
    pub swap_input_mint: String,

    /// Swap output mint in base58 (SOL).
    #[arg(long, default_value = "So11111111111111111111111111111111111111112")]
    pub swap_output_mint: String,

    /// Swap slippage tolerance for quote building (in bps).
    #[arg(long, default_value_t = 80)]
    pub swap_slippage_bps: u16,

    /// Lower bound on swap output ratio: output / input >= ratio / 10000.
    #[arg(long, default_value_t = 9500)]
    pub min_swap_output_ratio_bps: u16,

    /// Max loss for one cycle before circuit breaker triggers.
    #[arg(long, default_value_t = 50_000)]
    pub max_cycle_loss_lamports: i64,

    /// Maximum cumulative drawdown before pausing all execution.
    #[arg(long, default_value_t = 100_000)]
    pub max_drawdown_lamports: i64,

    /// Pause duration after a guardrail is triggered.
    #[arg(long, default_value_t = 600)]
    pub circuit_breaker_pause_secs: i64,

    /// Execution idempotency state file.
    #[arg(long, default_value = "execution-state.json")]
    pub execution_state_path: String,

    /// Base URL for Jupiter quote endpoint.
    #[arg(long, default_value = "https://quote-api.jup.ag/v6")]
    pub jupiter_quote_url: String,

    /// Base URL for Jupiter swap endpoint.
    #[arg(long, default_value = "https://quote-api.jup.ag/v6")]
    pub jupiter_swap_url: String,

    /// Optional wallet public key used for Jupiter build payload.
    #[arg(long)]
    pub wallet_public_key: Option<String>,

    /// Optional external perp execution endpoint for sell-short operation.
    #[arg(long)]
    pub perp_close_endpoint: Option<String>,

    /// Optional auth token header for perp execution endpoint.
    #[arg(long)]
    pub perp_api_token: Option<String>,

    /// Strategy program ID.
    #[arg(long, default_value = "11111111111111111111111111111111")]
    pub strategy_program: String,

    /// Strategy account to report execution state to.
    #[arg(long)]
    pub strategy_state: String,
}
