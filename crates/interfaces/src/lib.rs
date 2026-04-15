use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FundingSnapshot {
    pub market: MarketId,
    pub funding_bps: i64,
    pub observed_unix_secs: i64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum StrategyAction {
    IssueSkc,
    RedeemSkc,
    BuySolFromSwap,
    SellPerps,
    Payout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapResult {
    pub success: bool,
    pub input_amount: u64,
    pub output_amount: u64,
    pub fee_lamports: u64,
    pub tx_ref: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerpResult {
    pub success: bool,
    pub closed_position: bool,
    pub pnl_lamports: i64,
    pub tx_ref: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ExecutionContext {
    pub action: StrategyAction,
    pub market: MarketId,
    pub funding_bps: i64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[repr(u16)]
pub enum MarketId {
    Unknown = 0,
    SolPerp = 1,
}

impl Default for MarketId {
    fn default() -> Self {
        MarketId::Unknown
    }
}
