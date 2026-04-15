use anchor_lang::prelude::*;

declare_id!("11111111111111111111111111111111");

const STRATEGY_SEED: &[u8] = b"sukuk-strategy";
const SEED_A: &[u8] = b"vault";
const SEED_B: &[u8] = b"treasury";

#[derive(Accounts)]
pub struct InitializeStrategy<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,
    pub system_program: Program<'info, System>,
    #[account(init, payer = authority, seeds = [STRATEGY_SEED], bump, space = 0)]
    pub state: SystemAccount<'info>,
    #[account(init, payer = authority, seeds = [SEED_A, state.key().as_ref()], bump, space = 0)]
    pub vault: SystemAccount<'info>,
    #[account(init, payer = authority, seeds = [SEED_B, state.key().as_ref()], bump, space = 0)]
    pub treasury: SystemAccount<'info>,
}
