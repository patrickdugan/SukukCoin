use anchor_lang::prelude::*;
use anchor_spl::token::{self, Mint, Token, TokenAccount};

declare_id!("11111111111111111111111111111111");

const STRATEGY_SEED: &[u8] = b"sukuk-strategy";
const VAULT_SEED: &[u8] = b"sukuk-vault";
const DAO_TREASURY_SEED: &[u8] = b"sukuk-dao-treasury";
const DAO_STATE_SEED: &[u8] = b"sukuk-dao-state";
const SKC_MINT_SEED: &[u8] = b"sukuk-skc-mint";
const SKG_MINT_SEED: &[u8] = b"sukuk-skg-mint";
const ALLOCATION_PROPOSAL_SEED: &[u8] = b"sukuk-allocation-proposal";
const ALLOCATION_VOTE_SEED: &[u8] = b"sukuk-allocation-vote";
const SKC_MINT_DECIMALS: u8 = 9;
const SKG_MINT_DECIMALS: u8 = 9;
const DAO_REDEMPTION_FEE_BPS: u16 = 5;
const MAX_ALLOCATION_SLOTS: usize = 8;
const BASIS_POINTS: u128 = 10_000u128;
const STRATEGY_STATE_SPACE: usize = 564;
const ALLOCATION_PROPOSAL_SPACE: usize = 394;
const VOTE_RECORD_SPACE: usize = 81;
const DAO_STATE_SPACE: usize = 154;

const DEFAULT_SKG_MINT_PER_TX: u64 = 50_000_000; // 0.05 SOL equivalent in lamport units.
const DEFAULT_SKG_MINT_COOLDOWN_SECS: u32 = 3600;
const DEFAULT_ALLOCATION_FINALIZE_DELAY_SECS: u32 = 1800;
const DEFAULT_TREASURY_REINVEST_COOLDOWN_SECS: u32 = 3600;
const DEFAULT_DAO_PARAMETER_UPDATE_COOLDOWN_SECS: u32 = 3600;

#[program]
pub mod sukukcoin {
    use super::*;

    pub fn initialize_strategy(
        ctx: Context<InitializeStrategy>,
        dao_vote_period_secs: u32,
        dao_vote_quorum_bps: u16,
        dao_vote_approval_bps: u16,
    ) -> Result<()> {
        require!(dao_vote_period_secs > 0, StrategyError::InvalidVotePeriod);
        require!(
            dao_vote_quorum_bps <= 10_000,
            StrategyError::InvalidBasisPoints
        );
        require!(
            dao_vote_approval_bps <= 10_000,
            StrategyError::InvalidBasisPoints
        );

        let strategy = &mut ctx.accounts.strategy_state;
        strategy.admin = ctx.accounts.authority.key();
        strategy.skc_mint = ctx.accounts.skc_mint.key();
        strategy.skg_mint = ctx.accounts.skg_mint.key();
        strategy.redemption_fee_bps = DAO_REDEMPTION_FEE_BPS;
        strategy.total_shares = 0;
        strategy.dao_treasury_lamports = 0;
        strategy.total_nav_lamports = 0;
        strategy.offchain_nav_lamports = 0;
        strategy.last_nav_snapshot_unix = 0;
        strategy.asset_valuation_lamports = [0u64; MAX_ALLOCATION_SLOTS];
        strategy.asset_valuation_updated_at = [0i64; MAX_ALLOCATION_SLOTS];
        strategy.valuation_count = 0;
        strategy.next_proposal_id = 0;
        strategy.allocation_count = 0;
        strategy.dao_vote_period_secs = dao_vote_period_secs;
        strategy.dao_vote_quorum_bps = dao_vote_quorum_bps;
        strategy.dao_vote_approval_bps = dao_vote_approval_bps;
        strategy.asset_mints = [Pubkey::default(); MAX_ALLOCATION_SLOTS];
        strategy.allocation_bps = [0u16; MAX_ALLOCATION_SLOTS];

        let dao_state = &mut ctx.accounts.dao_state;
        dao_state.admin = ctx.accounts.authority.key();
        dao_state.strategy = strategy.key();
        dao_state.redemption_fee_bps = DAO_REDEMPTION_FEE_BPS;
        dao_state.dao_treasury_lamports = 0;
        dao_state.dao_vote_period_secs = dao_vote_period_secs;
        dao_state.dao_vote_quorum_bps = dao_vote_quorum_bps;
        dao_state.dao_vote_approval_bps = dao_vote_approval_bps;
        dao_state.max_skg_mint_per_tx = DEFAULT_SKG_MINT_PER_TX;
        dao_state.skg_mint_cooldown_secs = DEFAULT_SKG_MINT_COOLDOWN_SECS;
        dao_state.allocation_finalize_delay_secs = DEFAULT_ALLOCATION_FINALIZE_DELAY_SECS;
        dao_state.treasury_reinvest_cooldown_secs = DEFAULT_TREASURY_REINVEST_COOLDOWN_SECS;
        dao_state.dao_parameter_update_cooldown_secs = DEFAULT_DAO_PARAMETER_UPDATE_COOLDOWN_SECS;
        dao_state.last_skg_mint_at = 0;
        dao_state.last_allocation_finalize_at = 0;
        dao_state.last_treasury_reinvest_at = 0;
        dao_state.last_dao_parameter_update_at = 0;
        dao_state.created_at = Clock::get()?.unix_timestamp;

        emit!(StrategyInitialized {
            authority: strategy.admin,
            strategy: strategy.key(),
            skc_mint: strategy.skc_mint,
            skg_mint: strategy.skg_mint,
            redemption_fee_bps: DAO_REDEMPTION_FEE_BPS,
        });
        Ok(())
    }

    pub fn issue_shares(ctx: Context<IssueShares>, amount_lamports: u64) -> Result<()> {
        require!(amount_lamports > 0, StrategyError::AmountMustBePositive);
        require!(
            amount_lamports <= u64::MAX / 2,
            StrategyError::ArithmeticOverflow
        );

        let strategy = &mut ctx.accounts.strategy_state;
        let now = Clock::get()?.unix_timestamp;
        let rent = Rent::get()?;
        let authority_bump = ctx.bumps.strategy_state;
        let authority_seeds: &[&[u8]] = &[STRATEGY_SEED, &[authority_bump]];
        let authority_signer: &[&[&[u8]]] = &[authority_seeds];

        // Calculate shares against live pre-deposit NAV (excluding rent-exempt reserve)
        // and round down so deposits can never dilute or drain existing shareholders.
        let pre_vault_available =
            available_lamports(&ctx.accounts.strategy_vault.to_account_info(), &rent);
        let pre_deposit_nav =
            recompute_total_nav(pre_vault_available, strategy.offchain_nav_lamports)?;
        let shares_to_mint = calculate_shares_for_deposit(
            amount_lamports,
            strategy.total_shares,
            pre_deposit_nav,
        )?;
        require!(shares_to_mint > 0, StrategyError::ArithmeticUnderflow);

        let transfer_ctx = CpiContext::new(
            ctx.accounts.system_program.to_account_info(),
            anchor_lang::system_program::Transfer {
                from: ctx.accounts.contributor.to_account_info(),
                to: ctx.accounts.strategy_vault.to_account_info(),
            },
        );
        anchor_lang::system_program::transfer(transfer_ctx, amount_lamports)?;
        let post_vault_available =
            available_lamports(&ctx.accounts.strategy_vault.to_account_info(), &rent);

        let mint_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            token::MintTo {
                mint: ctx.accounts.skc_mint.to_account_info(),
                to: ctx.accounts.contributor_skc_token_account.to_account_info(),
                authority: strategy.to_account_info(),
            },
            authority_signer,
        );
        token::mint_to(mint_ctx, shares_to_mint)?;

        strategy.total_shares = strategy
            .total_shares
            .checked_add(shares_to_mint)
            .ok_or(StrategyError::ArithmeticOverflow)?;
        strategy.total_nav_lamports =
            recompute_total_nav(post_vault_available, strategy.offchain_nav_lamports)?;
        strategy.last_nav_snapshot_unix = now;

        emit!(SharesIssued {
            strategy: strategy.key(),
            contributor: ctx.accounts.contributor.key(),
            lamports: amount_lamports,
            shares: shares_to_mint,
            total_nav_lamports: strategy.total_nav_lamports,
        });
        Ok(())
    }

    pub fn redeem_shares(ctx: Context<RedeemShares>, shares: u64) -> Result<()> {
        require!(shares > 0, StrategyError::AmountMustBePositive);
        let strategy = &mut ctx.accounts.strategy_state;
        let dao_state = &mut ctx.accounts.dao_state;
        let now = Clock::get()?.unix_timestamp;
        let rent = Rent::get()?;
        require!(
            dao_state.redemption_fee_bps <= 10_000,
            StrategyError::InvalidFeeBasisPoints
        );
        require!(
            shares <= strategy.total_shares,
            StrategyError::InsufficientStrategyLiquidity
        );

        let vault_info = ctx.accounts.strategy_vault.to_account_info();
        let pre_vault_available = available_lamports(&vault_info, &rent);
        let current_nav =
            recompute_total_nav(pre_vault_available, strategy.offchain_nav_lamports)?;
        let gross_lamports =
            shares_to_gross_lamports(shares, strategy.total_shares, current_nav)?;
        require!(gross_lamports > 0, StrategyError::ArithmeticUnderflow);
        let fee_u128 = u128::from(gross_lamports)
            .checked_mul(u128::from(dao_state.redemption_fee_bps))
            .ok_or(StrategyError::ArithmeticOverflow)?
            .checked_div(BASIS_POINTS)
            .ok_or(StrategyError::ArithmeticOverflow)?;
        let fee = u64::try_from(fee_u128).map_err(|_| StrategyError::ArithmeticOverflow)?;
        let net = gross_lamports
            .checked_sub(fee)
            .ok_or(StrategyError::ArithmeticUnderflow)?;

        require!(
            pre_vault_available >= gross_lamports,
            StrategyError::InsufficientStrategyLiquidity
        );

        let mint_ctx = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            token::Burn {
                mint: ctx.accounts.skc_mint.to_account_info(),
                from: ctx.accounts.contributor_skc_token_account.to_account_info(),
                authority: ctx.accounts.contributor.to_account_info(),
            },
        );
        token::burn(mint_ctx, shares)?;

        if fee > 0 {
            transfer_pda_lamports(
                &vault_info,
                &ctx.accounts.dao_treasury.to_account_info(),
                fee,
                &rent,
            )?;
        }

        if net > 0 {
            transfer_pda_lamports(
                &vault_info,
                &ctx.accounts.contributor.to_account_info(),
                net,
                &rent,
            )?;
        }

        let post_vault_available = available_lamports(&vault_info, &rent);
        strategy.total_shares = strategy
            .total_shares
            .checked_sub(shares)
            .ok_or(StrategyError::ArithmeticUnderflow)?;
        strategy.dao_treasury_lamports = strategy
            .dao_treasury_lamports
            .checked_add(fee)
            .ok_or(StrategyError::ArithmeticOverflow)?;
        dao_state.dao_treasury_lamports = dao_state
            .dao_treasury_lamports
            .checked_add(fee)
            .ok_or(StrategyError::ArithmeticOverflow)?;
        strategy.total_nav_lamports =
            recompute_total_nav(post_vault_available, strategy.offchain_nav_lamports)?;
        strategy.last_nav_snapshot_unix = now;

        emit!(SharesRedeemed {
            strategy: strategy.key(),
            contributor: ctx.accounts.contributor.key(),
            shares,
            gross_lamports,
            fee_lamports: fee,
            net_lamports: net,
            total_nav_lamports: strategy.total_nav_lamports,
        });
        Ok(())
    }

    pub fn mint_skg(ctx: Context<MintSkg>, amount: u64) -> Result<()> {
        require!(amount > 0, StrategyError::AmountMustBePositive);
        let strategy = &ctx.accounts.strategy_state;
        let admin_key = ctx.accounts.admin.key();
        let dao_state = &mut ctx.accounts.dao_state;
        let now = Clock::get()?.unix_timestamp;
        require!(
            admin_key == dao_state.admin && admin_key == strategy.admin,
            StrategyError::Unauthorized
        );
        require!(
            amount <= dao_state.max_skg_mint_per_tx,
            StrategyError::MintAmountExceedsLimit
        );
        assert_cooldown_elapsed(
            dao_state.last_skg_mint_at,
            dao_state.skg_mint_cooldown_secs,
            now,
            StrategyError::SkgMintCooldownActive,
        )?;

        require!(amount <= u64::MAX / 2, StrategyError::ArithmeticOverflow);
        let authority_bump = ctx.bumps.strategy_state;
        let authority_seeds: &[&[u8]] = &[STRATEGY_SEED, &[authority_bump]];
        let skg_authority_signer: &[&[&[u8]]] = &[authority_seeds];

        let mint_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            token::MintTo {
                mint: ctx.accounts.skg_mint.to_account_info(),
                to: ctx.accounts.recipient_skg_account.to_account_info(),
                authority: strategy.to_account_info(),
            },
            skg_authority_signer,
        );
        token::mint_to(mint_ctx, amount)?;
        dao_state.last_skg_mint_at = now;

        emit!(SkgMinted {
            strategy: strategy.key(),
            recipient: ctx.accounts.recipient_skg_account.key(),
            amount,
        });
        Ok(())
    }

    pub fn create_allocation_proposal(
        ctx: Context<CreateAllocationProposal>,
        asset_count: u8,
        asset_mints: [Pubkey; MAX_ALLOCATION_SLOTS],
        allocation_bps: [u16; MAX_ALLOCATION_SLOTS],
        voting_period_secs: Option<u32>,
    ) -> Result<()> {
        let strategy = &mut ctx.accounts.strategy_state;
        let count = usize::from(asset_count);
        require!(count > 0, StrategyError::NoAllocationsProvided);
        require!(count <= MAX_ALLOCATION_SLOTS, StrategyError::TooManyAssets);
        require!(
            ctx.accounts.proposer_skg_account.amount > 0,
            StrategyError::InsufficientGovernanceTokens
        );

        let mut total_bps: u32 = 0;
        let mut seen: [Pubkey; MAX_ALLOCATION_SLOTS] = [Pubkey::default(); MAX_ALLOCATION_SLOTS];
        for i in 0..count {
            require!(
                asset_mints[i] != Pubkey::default(),
                StrategyError::AssetMismatch
            );
            require!(allocation_bps[i] > 0, StrategyError::InvalidBasisPoints);
            for j in 0..i {
                require!(asset_mints[i] != seen[j], StrategyError::DuplicateAsset);
            }
            seen[i] = asset_mints[i];
            total_bps = total_bps
                .checked_add(u32::from(allocation_bps[i]))
                .ok_or(StrategyError::ArithmeticOverflow)?;
        }
        require!(
            total_bps == 10_000u32,
            StrategyError::AllocationMustSumTo10000
        );

        let now = Clock::get()?.unix_timestamp;
        let proposal = &mut ctx.accounts.proposal;
        let dao_state = &ctx.accounts.dao_state;
        let period = voting_period_secs.unwrap_or(dao_state.dao_vote_period_secs);
        require!(
            period > 0 && period >= dao_state.dao_vote_period_secs,
            StrategyError::InvalidVotePeriod
        );

        proposal.strategy = strategy.key();
        proposal.proposal_id = strategy.next_proposal_id;
        proposal.proposer = ctx.accounts.proposer.key();
        proposal.created_at = now;
        proposal.voting_ends_at = now
            .checked_add(i64::from(period))
            .ok_or(StrategyError::ArithmeticOverflow)?;
        proposal.status = ProposalStatus::Draft as u8;
        proposal.yes_weight = 0;
        proposal.no_weight = 0;
        proposal.finalized_at = 0;
        proposal.asset_count = asset_count;
        proposal.asset_mints = [Pubkey::default(); MAX_ALLOCATION_SLOTS];
        proposal.allocation_bps = [0u16; MAX_ALLOCATION_SLOTS];
        for i in 0..count {
            proposal.asset_mints[i] = asset_mints[i];
            proposal.allocation_bps[i] = allocation_bps[i];
        }

        strategy.next_proposal_id = strategy
            .next_proposal_id
            .checked_add(1)
            .ok_or(StrategyError::ArithmeticOverflow)?;

        emit!(AllocationProposalCreated {
            strategy: strategy.key(),
            proposer: ctx.accounts.proposer.key(),
            proposal: proposal.key(),
            proposal_id: proposal.proposal_id,
            asset_count,
            voting_ends_at: proposal.voting_ends_at,
        });
        Ok(())
    }

    pub fn cast_allocation_vote(ctx: Context<CastAllocationVote>, support: bool) -> Result<()> {
        let proposal = &mut ctx.accounts.proposal;
        let strategy = &ctx.accounts.strategy_state;
        require!(
            ctx.accounts.voter_skg_account.amount > 0,
            StrategyError::InsufficientGovernanceTokens
        );
        require!(
            proposal.status == ProposalStatus::Draft as u8,
            StrategyError::ProposalNotActive
        );
        require!(
            proposal.voting_ends_at > Clock::get()?.unix_timestamp,
            StrategyError::VotingClosed
        );
        require!(
            proposal.asset_count > 0,
            StrategyError::NoAllocationsProvided
        );
        require!(
            ctx.accounts.voter_skg_account.mint == strategy.skg_mint,
            StrategyError::InvalidGovernanceMint
        );

        let vote_weight = ctx.accounts.voter_skg_account.amount;
        let vote_record = &mut ctx.accounts.vote_record;
        vote_record.proposal = proposal.key();
        vote_record.voter = ctx.accounts.voter.key();
        vote_record.weight = vote_weight;
        vote_record.support = support;

        if support {
            proposal.yes_weight = proposal
                .yes_weight
                .checked_add(vote_weight)
                .ok_or(StrategyError::ArithmeticOverflow)?;
        } else {
            proposal.no_weight = proposal
                .no_weight
                .checked_add(vote_weight)
                .ok_or(StrategyError::ArithmeticOverflow)?;
        }

        emit!(AllocationVoteCast {
            proposal: proposal.key(),
            voter: ctx.accounts.voter.key(),
            support,
            weight: vote_weight,
            yes_weight: proposal.yes_weight,
            no_weight: proposal.no_weight,
        });
        Ok(())
    }

    pub fn finalize_allocation_proposal(ctx: Context<FinalizeAllocationProposal>) -> Result<()> {
        let strategy = &mut ctx.accounts.strategy_state;
        let proposal = &mut ctx.accounts.proposal;
        let dao_state = &mut ctx.accounts.dao_state;
        let now = Clock::get()?.unix_timestamp;
        assert_delay_elapsed(
            proposal.voting_ends_at,
            dao_state.allocation_finalize_delay_secs,
            now,
            StrategyError::AllocationFinalizeDelayActive,
        )?;
        require!(
            proposal.status == ProposalStatus::Draft as u8,
            StrategyError::ProposalAlreadyFinalized
        );
        require!(
            proposal.voting_ends_at <= now,
            StrategyError::VotingPeriodNotOver
        );

        let total_votes = proposal
            .yes_weight
            .checked_add(proposal.no_weight)
            .ok_or(StrategyError::ArithmeticOverflow)?;
        let skg_supply = ctx.accounts.skg_mint.supply;
        require!(
            skg_supply > 0 && total_votes > 0,
            StrategyError::ProposalFailedQuorum
        );
        let required_quorum =
            proportion_ceil(skg_supply, dao_state.dao_vote_quorum_bps, 10_000)?;
        let required_approval =
            proportion_ceil(skg_supply, dao_state.dao_vote_approval_bps, 10_000)?;
        require!(
            total_votes >= required_quorum,
            StrategyError::ProposalFailedQuorum
        );
        require!(
            proposal.yes_weight > proposal.no_weight,
            StrategyError::ProposalFailedVotingMajority
        );
        require!(
            proposal.yes_weight >= required_approval,
            StrategyError::ProposalFailedApproval
        );

        let rent = Rent::get()?;
        strategy.allocation_count = proposal.asset_count;
        strategy.asset_mints = proposal.asset_mints;
        strategy.allocation_bps = proposal.allocation_bps;
        strategy.valuation_count = 0;
        strategy.offchain_nav_lamports = 0;
        strategy.asset_valuation_lamports = [0u64; MAX_ALLOCATION_SLOTS];
        strategy.asset_valuation_updated_at = [0i64; MAX_ALLOCATION_SLOTS];
        strategy.total_nav_lamports = recompute_total_nav(
            available_lamports(&ctx.accounts.strategy_vault.to_account_info(), &rent),
            strategy.offchain_nav_lamports,
        )?;
        strategy.last_nav_snapshot_unix = now;
        proposal.status = ProposalStatus::Approved as u8;
        proposal.finalized_at = now;
        dao_state.last_allocation_finalize_at = now;

        emit!(AllocationProposalFinalized {
            proposal: proposal.key(),
            strategy: strategy.key(),
            approved: true,
            yes_weight: proposal.yes_weight,
            no_weight: proposal.no_weight,
            finalized_at: now,
            asset_count: proposal.asset_count,
        });
        Ok(())
    }

    pub fn reject_allocation_proposal(ctx: Context<FinalizeAllocationProposal>) -> Result<()> {
        let proposal = &mut ctx.accounts.proposal;
        let now = Clock::get()?.unix_timestamp;
        let dao_state = &mut ctx.accounts.dao_state;
        assert_delay_elapsed(
            proposal.voting_ends_at,
            dao_state.allocation_finalize_delay_secs,
            now,
            StrategyError::AllocationFinalizeDelayActive,
        )?;
        require!(
            proposal.status == ProposalStatus::Draft as u8,
            StrategyError::ProposalAlreadyFinalized
        );
        require!(
            proposal.voting_ends_at <= now,
            StrategyError::VotingPeriodNotOver
        );
        // A passing proposal cannot be permissionlessly griefed/rejected.
        let passed = proposal_passes(
            proposal.yes_weight,
            proposal.no_weight,
            ctx.accounts.skg_mint.supply,
            dao_state.dao_vote_quorum_bps,
            dao_state.dao_vote_approval_bps,
        )?;
        require!(!passed, StrategyError::ProposalWrongState);

        proposal.status = ProposalStatus::Rejected as u8;
        proposal.finalized_at = now;
        dao_state.last_allocation_finalize_at = now;

        emit!(AllocationProposalFinalized {
            proposal: proposal.key(),
            strategy: proposal.strategy,
            approved: false,
            yes_weight: proposal.yes_weight,
            no_weight: proposal.no_weight,
            finalized_at: now,
            asset_count: proposal.asset_count,
        });
        Ok(())
    }

    pub fn report_asset_valuations(
        ctx: Context<ReportAssetValuations>,
        valuation_count: u8,
        asset_mints: [Pubkey; MAX_ALLOCATION_SLOTS],
        valuation_lamports: [u64; MAX_ALLOCATION_SLOTS],
    ) -> Result<()> {
        let strategy = &mut ctx.accounts.strategy_state;
        let admin_key = ctx.accounts.admin.key();
        require!(
            ctx.accounts.dao_state.admin == admin_key && strategy.admin == admin_key,
            StrategyError::Unauthorized
        );
        require!(
            valuation_count <= MAX_ALLOCATION_SLOTS as u8,
            StrategyError::TooManyAssets
        );
        require!(
            valuation_count == strategy.allocation_count,
            StrategyError::AssetCountMismatch
        );
        let count = usize::from(valuation_count);
        for i in 0..count {
            require!(
                asset_mints[i] == strategy.asset_mints[i],
                StrategyError::AssetMismatch
            );
        }

        let now = Clock::get()?.unix_timestamp;
        let rent = Rent::get()?;
        strategy.valuation_count = valuation_count;
        strategy.asset_valuation_lamports = [0u64; MAX_ALLOCATION_SLOTS];
        strategy.asset_valuation_updated_at = [0i64; MAX_ALLOCATION_SLOTS];
        let mut offchain_total = 0u64;
        for i in 0..count {
            strategy.asset_valuation_lamports[i] = valuation_lamports[i];
            strategy.asset_valuation_updated_at[i] = now;
            offchain_total = offchain_total
                .checked_add(valuation_lamports[i])
                .ok_or(StrategyError::ArithmeticOverflow)?;
        }
        strategy.offchain_nav_lamports = offchain_total;
        strategy.total_nav_lamports = recompute_total_nav(
            available_lamports(&ctx.accounts.strategy_vault.to_account_info(), &rent),
            strategy.offchain_nav_lamports,
        )?;
        strategy.last_nav_snapshot_unix = now;

        emit!(AssetValuationReported {
            strategy: strategy.key(),
            valuation_count,
            offchain_nav_lamports: offchain_total,
            total_nav_lamports: strategy.total_nav_lamports,
        });
        Ok(())
    }

    pub fn close_allocation_proposal(ctx: Context<CloseAllocationProposal>) -> Result<()> {
        let closer = ctx.accounts.closer.key();
        require!(
            closer == ctx.accounts.dao_state.admin || closer == ctx.accounts.proposal.proposer,
            StrategyError::Unauthorized
        );
        let proposal = &ctx.accounts.proposal;
        require!(
            proposal.status != ProposalStatus::Draft as u8,
            StrategyError::ProposalNotReadyForClose
        );
        emit!(AllocationProposalClosed {
            proposal: proposal.key(),
            strategy: proposal.strategy,
            proposer: proposal.proposer,
            status: proposal.status,
            asset_count: proposal.asset_count,
            yes_weight: proposal.yes_weight,
            no_weight: proposal.no_weight,
        });
        Ok(())
    }

    pub fn close_vote_record(ctx: Context<CloseVoteRecord>) -> Result<()> {
        let closer = ctx.accounts.closer.key();
        require!(
            closer == ctx.accounts.dao_state.admin || closer == ctx.accounts.vote_record.voter,
            StrategyError::Unauthorized
        );
        require!(
            ctx.accounts.proposal.status != ProposalStatus::Draft as u8,
            StrategyError::ProposalNotReadyForClose
        );
        emit!(AllocationVoteRecordClosed {
            proposal: ctx.accounts.vote_record.proposal,
            voter: ctx.accounts.vote_record.voter,
            weight: ctx.accounts.vote_record.weight,
            support: ctx.accounts.vote_record.support,
        });
        Ok(())
    }

    pub fn set_dao_parameters(
        ctx: Context<SetDaoParameters>,
        voting_period_secs: Option<u32>,
        quorum_bps: Option<u16>,
        approval_bps: Option<u16>,
        max_skg_mint_per_tx: Option<u64>,
        skg_mint_cooldown_secs: Option<u32>,
        allocation_finalize_delay_secs: Option<u32>,
        treasury_reinvest_cooldown_secs: Option<u32>,
        dao_parameter_update_cooldown_secs: Option<u32>,
    ) -> Result<()> {
        let strategy = &mut ctx.accounts.strategy_state;
        let dao_state = &mut ctx.accounts.dao_state;
        let admin_key = ctx.accounts.admin.key();
        require!(
            dao_state.admin == admin_key && strategy.admin == admin_key,
            StrategyError::Unauthorized
        );
        let now = Clock::get()?.unix_timestamp;
        assert_cooldown_elapsed(
            dao_state.last_dao_parameter_update_at,
            dao_state.dao_parameter_update_cooldown_secs,
            now,
            StrategyError::DaoParameterUpdateCooldownActive,
        )?;
        if let Some(period) = voting_period_secs {
            require!(period > 0, StrategyError::InvalidVotePeriod);
            strategy.dao_vote_period_secs = period;
            dao_state.dao_vote_period_secs = period;
        }
        if let Some(quorum) = quorum_bps {
            require!(quorum <= 10_000, StrategyError::InvalidBasisPoints);
            strategy.dao_vote_quorum_bps = quorum;
            dao_state.dao_vote_quorum_bps = quorum;
        }
        if let Some(approval) = approval_bps {
            require!(approval <= 10_000, StrategyError::InvalidBasisPoints);
            strategy.dao_vote_approval_bps = approval;
            dao_state.dao_vote_approval_bps = approval;
        }
        if let Some(limit) = max_skg_mint_per_tx {
            require!(
                limit > 0 && limit <= u64::MAX / 2,
                StrategyError::InvalidAmount
            );
            dao_state.max_skg_mint_per_tx = limit;
        }
        if let Some(cooldown) = skg_mint_cooldown_secs {
            dao_state.skg_mint_cooldown_secs = cooldown;
        }
        if let Some(delay) = allocation_finalize_delay_secs {
            dao_state.allocation_finalize_delay_secs = delay;
        }
        if let Some(cooldown) = treasury_reinvest_cooldown_secs {
            dao_state.treasury_reinvest_cooldown_secs = cooldown;
        }
        if let Some(cooldown) = dao_parameter_update_cooldown_secs {
            dao_state.dao_parameter_update_cooldown_secs = cooldown;
        }
        dao_state.last_dao_parameter_update_at = now;

        emit!(DaoParametersUpdated {
            strategy: strategy.key(),
            redemption_fee_bps: dao_state.redemption_fee_bps,
            voting_period_secs: strategy.dao_vote_period_secs,
            quorum_bps: strategy.dao_vote_quorum_bps,
            approval_bps: strategy.dao_vote_approval_bps,
            max_skg_mint_per_tx: dao_state.max_skg_mint_per_tx,
            skg_mint_cooldown_secs: dao_state.skg_mint_cooldown_secs,
            allocation_finalize_delay_secs: dao_state.allocation_finalize_delay_secs,
            treasury_reinvest_cooldown_secs: dao_state.treasury_reinvest_cooldown_secs,
            dao_parameter_update_cooldown_secs: dao_state.dao_parameter_update_cooldown_secs,
        });
        Ok(())
    }

    pub fn reinvest_dao_treasury(ctx: Context<ReinvestDaoTreasury>, amount: u64) -> Result<()> {
        let strategy = &mut ctx.accounts.strategy_state;
        let dao_state = &mut ctx.accounts.dao_state;
        let now = Clock::get()?.unix_timestamp;
        let rent = Rent::get()?;
        let admin_key = ctx.accounts.admin.key();
        require!(
            dao_state.admin == admin_key && strategy.admin == admin_key,
            StrategyError::Unauthorized
        );
        assert_cooldown_elapsed(
            dao_state.last_treasury_reinvest_at,
            dao_state.treasury_reinvest_cooldown_secs,
            now,
            StrategyError::DaoTreasuryReinvestCooldownActive,
        )?;
        let treasury_info = ctx.accounts.dao_treasury.to_account_info();
        let vault_info = ctx.accounts.strategy_vault.to_account_info();
        let treasury_available = available_lamports(&treasury_info, &rent);
        let max_reinvest = treasury_available
            .min(dao_state.dao_treasury_lamports)
            .min(strategy.dao_treasury_lamports);
        let transfer_amount = if amount == 0 { max_reinvest } else { amount };
        require!(transfer_amount > 0, StrategyError::AmountMustBePositive);
        require!(
            transfer_amount <= max_reinvest,
            StrategyError::InsufficientTreasuryLiquidity
        );

        transfer_pda_lamports(&treasury_info, &vault_info, transfer_amount, &rent)?;

        strategy.dao_treasury_lamports = strategy
            .dao_treasury_lamports
            .checked_sub(transfer_amount)
            .ok_or(StrategyError::ArithmeticUnderflow)?;
        dao_state.dao_treasury_lamports = dao_state
            .dao_treasury_lamports
            .checked_sub(transfer_amount)
            .ok_or(StrategyError::ArithmeticUnderflow)?;
        strategy.total_nav_lamports = recompute_total_nav(
            available_lamports(&vault_info, &rent),
            strategy.offchain_nav_lamports,
        )?;
        strategy.last_nav_snapshot_unix = now;
        dao_state.last_treasury_reinvest_at = now;

        emit!(DaoTreasuryReinvested {
            strategy: strategy.key(),
            source: ctx.accounts.dao_treasury.key(),
            destination: ctx.accounts.strategy_vault.key(),
            amount: transfer_amount,
        });
        Ok(())
    }
}

#[derive(Accounts)]
pub struct InitializeStrategy<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,

    #[account(
        init,
        payer = authority,
        seeds = [STRATEGY_SEED],
        bump,
        space = STRATEGY_STATE_SPACE
    )]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        init,
        payer = authority,
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump,
        space = DAO_STATE_SPACE
    )]
    pub dao_state: Account<'info, DaoState>,

    #[account(
        init,
        payer = authority,
        seeds = [VAULT_SEED, strategy_state.key().as_ref()],
        bump,
        space = 8
    )]
    pub strategy_vault: Account<'info, StrategyVault>,

    #[account(
        init,
        payer = authority,
        seeds = [DAO_TREASURY_SEED, strategy_state.key().as_ref()],
        bump,
        space = 8
    )]
    pub dao_treasury: Account<'info, StrategyVault>,

    #[account(
        init,
        payer = authority,
        seeds = [SKC_MINT_SEED, strategy_state.key().as_ref()],
        bump,
        mint::decimals = SKC_MINT_DECIMALS,
        mint::authority = strategy_state,
    )]
    pub skc_mint: Account<'info, Mint>,

    #[account(
        init,
        payer = authority,
        seeds = [SKG_MINT_SEED, strategy_state.key().as_ref()],
        bump,
        mint::decimals = SKG_MINT_DECIMALS,
        mint::authority = strategy_state,
    )]
    pub skg_mint: Account<'info, Mint>,

    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
    pub rent: Sysvar<'info, Rent>,
}

#[derive(Accounts)]
pub struct IssueShares<'info> {
    #[account(mut)]
    pub contributor: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        seeds = [VAULT_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub strategy_vault: Account<'info, StrategyVault>,
    #[account(
        mut,
        constraint = contributor_skc_token_account.owner == contributor.key(),
        constraint = contributor_skc_token_account.mint == strategy_state.skc_mint
    )]
    pub contributor_skc_token_account: Account<'info, TokenAccount>,
    #[account(mut, address = strategy_state.skc_mint)]
    pub skc_mint: Account<'info, Mint>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct RedeemShares<'info> {
    #[account(mut)]
    pub contributor: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        seeds = [VAULT_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub strategy_vault: Account<'info, StrategyVault>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
    #[account(
        mut,
        seeds = [DAO_TREASURY_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_treasury: Account<'info, StrategyVault>,
    #[account(
        mut,
        constraint = contributor_skc_token_account.owner == contributor.key(),
        constraint = contributor_skc_token_account.mint == strategy_state.skc_mint
    )]
    pub contributor_skc_token_account: Account<'info, TokenAccount>,
    #[account(mut, address = strategy_state.skc_mint)]
    pub skc_mint: Account<'info, Mint>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct MintSkg<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
    #[account(
        mut,
        constraint = recipient_skg_account.mint == strategy_state.skg_mint
    )]
    pub recipient_skg_account: Account<'info, TokenAccount>,
    #[account(mut, address = strategy_state.skg_mint)]
    pub skg_mint: Account<'info, Mint>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct CreateAllocationProposal<'info> {
    #[account(mut)]
    pub proposer: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        init,
        payer = proposer,
        seeds = [ALLOCATION_PROPOSAL_SEED, strategy_state.key().as_ref(), strategy_state.next_proposal_id.to_le_bytes().as_ref()],
        bump,
        space = ALLOCATION_PROPOSAL_SPACE
    )]
    pub proposal: Account<'info, AllocationProposal>,
    pub system_program: Program<'info, System>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
    #[account(
        mut,
        constraint = proposer_skg_account.owner == proposer.key(),
        constraint = proposer_skg_account.mint == strategy_state.skg_mint
    )]
    pub proposer_skg_account: Account<'info, TokenAccount>,
}

#[derive(Accounts)]
pub struct CastAllocationVote<'info> {
    #[account(mut)]
    pub voter: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        constraint = proposal.strategy == strategy_state.key(),
        seeds = [ALLOCATION_PROPOSAL_SEED, strategy_state.key().as_ref(), &proposal.proposal_id.to_le_bytes()],
        bump
    )]
    pub proposal: Account<'info, AllocationProposal>,
    #[account(
        init,
        payer = voter,
        seeds = [ALLOCATION_VOTE_SEED, proposal.key().as_ref(), voter.key().as_ref()],
        bump,
        space = VOTE_RECORD_SPACE
    )]
    pub vote_record: Account<'info, VoteRecord>,
    #[account(
        mut,
        constraint = voter_skg_account.owner == voter.key(),
        constraint = voter_skg_account.mint == strategy_state.skg_mint
    )]
    pub voter_skg_account: Account<'info, TokenAccount>,
    pub system_program: Program<'info, System>,
    #[account(
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
}

#[derive(Accounts)]
pub struct FinalizeAllocationProposal<'info> {
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        constraint = proposal.strategy == strategy_state.key(),
        seeds = [ALLOCATION_PROPOSAL_SEED, strategy_state.key().as_ref(), &proposal.proposal_id.to_le_bytes()],
        bump
    )]
    pub proposal: Account<'info, AllocationProposal>,
    #[account(address = strategy_state.skg_mint)]
    pub skg_mint: Account<'info, Mint>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
    #[account(
        mut,
        seeds = [VAULT_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub strategy_vault: Account<'info, StrategyVault>,
}

#[derive(Accounts)]
pub struct CloseAllocationProposal<'info> {
    #[account(mut)]
    pub closer: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        close = closer,
        constraint = proposal.strategy == strategy_state.key(),
        seeds = [ALLOCATION_PROPOSAL_SEED, strategy_state.key().as_ref(), &proposal.proposal_id.to_le_bytes()],
        bump
    )]
    pub proposal: Account<'info, AllocationProposal>,
    #[account(
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
}

#[derive(Accounts)]
pub struct ReportAssetValuations<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
    #[account(
        mut,
        seeds = [VAULT_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub strategy_vault: Account<'info, StrategyVault>,
}

#[derive(Accounts)]
pub struct CloseVoteRecord<'info> {
    #[account(mut)]
    pub closer: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        close = closer,
        constraint = vote_record.proposal == proposal.key(),
        seeds = [ALLOCATION_VOTE_SEED, proposal.key().as_ref(), vote_record.voter.as_ref()],
        bump
    )]
    pub vote_record: Account<'info, VoteRecord>,
    #[account(
        mut,
        constraint = proposal.strategy == strategy_state.key(),
        constraint = proposal.status != ProposalStatus::Draft as u8 @ StrategyError::ProposalNotReadyForClose,
        seeds = [ALLOCATION_PROPOSAL_SEED, strategy_state.key().as_ref(), &proposal.proposal_id.to_le_bytes()],
        bump
    )]
    pub proposal: Account<'info, AllocationProposal>,
    #[account(
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
}

#[derive(Accounts)]
pub struct SetDaoParameters<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
}

#[derive(Accounts)]
pub struct ReinvestDaoTreasury<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(mut, seeds = [STRATEGY_SEED], bump)]
    pub strategy_state: Account<'info, StrategyState>,
    #[account(
        mut,
        constraint = dao_state.strategy == strategy_state.key(),
        seeds = [DAO_STATE_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_state: Account<'info, DaoState>,
    #[account(
        mut,
        seeds = [VAULT_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub strategy_vault: Account<'info, StrategyVault>,
    #[account(
        mut,
        seeds = [DAO_TREASURY_SEED, strategy_state.key().as_ref()],
        bump
    )]
    pub dao_treasury: Account<'info, StrategyVault>,
    pub system_program: Program<'info, System>,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ProposalStatus {
    Draft = 0,
    Approved = 1,
    Rejected = 2,
}

#[account]
pub struct StrategyState {
    pub admin: Pubkey,
    pub skc_mint: Pubkey,
    pub skg_mint: Pubkey,
    pub redemption_fee_bps: u16,
    pub total_nav_lamports: u64,
    pub offchain_nav_lamports: u64,
    pub total_shares: u64,
    pub dao_treasury_lamports: u64,
    pub last_nav_snapshot_unix: i64,
    pub next_proposal_id: u64,
    pub allocation_count: u8,
    pub dao_vote_period_secs: u32,
    pub dao_vote_quorum_bps: u16,
    pub dao_vote_approval_bps: u16,
    pub valuation_count: u8,
    pub asset_mints: [Pubkey; MAX_ALLOCATION_SLOTS],
    pub allocation_bps: [u16; MAX_ALLOCATION_SLOTS],
    pub asset_valuation_lamports: [u64; MAX_ALLOCATION_SLOTS],
    pub asset_valuation_updated_at: [i64; MAX_ALLOCATION_SLOTS],
}

#[account]
pub struct StrategyVault {}

#[account]
pub struct DaoState {
    pub admin: Pubkey,
    pub strategy: Pubkey,
    pub redemption_fee_bps: u16,
    pub dao_treasury_lamports: u64,
    pub dao_vote_period_secs: u32,
    pub dao_vote_quorum_bps: u16,
    pub dao_vote_approval_bps: u16,
    pub max_skg_mint_per_tx: u64,
    pub skg_mint_cooldown_secs: u32,
    pub allocation_finalize_delay_secs: u32,
    pub treasury_reinvest_cooldown_secs: u32,
    pub dao_parameter_update_cooldown_secs: u32,
    pub last_skg_mint_at: i64,
    pub last_allocation_finalize_at: i64,
    pub last_treasury_reinvest_at: i64,
    pub last_dao_parameter_update_at: i64,
    pub created_at: i64,
}

#[account]
pub struct AllocationProposal {
    pub strategy: Pubkey,
    pub proposal_id: u64,
    pub proposer: Pubkey,
    pub created_at: i64,
    pub voting_ends_at: i64,
    pub yes_weight: u64,
    pub no_weight: u64,
    pub status: u8,
    pub asset_count: u8,
    pub finalized_at: i64,
    pub asset_mints: [Pubkey; MAX_ALLOCATION_SLOTS],
    pub allocation_bps: [u16; MAX_ALLOCATION_SLOTS],
}

#[account]
pub struct VoteRecord {
    pub proposal: Pubkey,
    pub voter: Pubkey,
    pub weight: u64,
    pub support: bool,
}

#[event]
pub struct StrategyInitialized {
    pub authority: Pubkey,
    pub strategy: Pubkey,
    pub skc_mint: Pubkey,
    pub skg_mint: Pubkey,
    pub redemption_fee_bps: u16,
}

#[event]
pub struct SharesIssued {
    pub strategy: Pubkey,
    pub contributor: Pubkey,
    pub lamports: u64,
    pub shares: u64,
    pub total_nav_lamports: u64,
}

#[event]
pub struct SharesRedeemed {
    pub strategy: Pubkey,
    pub contributor: Pubkey,
    pub shares: u64,
    pub gross_lamports: u64,
    pub fee_lamports: u64,
    pub net_lamports: u64,
    pub total_nav_lamports: u64,
}

#[event]
pub struct AssetValuationReported {
    pub strategy: Pubkey,
    pub valuation_count: u8,
    pub offchain_nav_lamports: u64,
    pub total_nav_lamports: u64,
}

#[event]
pub struct SkgMinted {
    pub strategy: Pubkey,
    pub recipient: Pubkey,
    pub amount: u64,
}

#[event]
pub struct AllocationProposalCreated {
    pub strategy: Pubkey,
    pub proposer: Pubkey,
    pub proposal: Pubkey,
    pub proposal_id: u64,
    pub asset_count: u8,
    pub voting_ends_at: i64,
}

#[event]
pub struct AllocationVoteCast {
    pub proposal: Pubkey,
    pub voter: Pubkey,
    pub support: bool,
    pub weight: u64,
    pub yes_weight: u64,
    pub no_weight: u64,
}

#[event]
pub struct AllocationProposalFinalized {
    pub proposal: Pubkey,
    pub strategy: Pubkey,
    pub approved: bool,
    pub yes_weight: u64,
    pub no_weight: u64,
    pub finalized_at: i64,
    pub asset_count: u8,
}

#[event]
pub struct DaoTreasuryReinvested {
    pub strategy: Pubkey,
    pub source: Pubkey,
    pub destination: Pubkey,
    pub amount: u64,
}

#[event]
pub struct DaoParametersUpdated {
    pub strategy: Pubkey,
    pub redemption_fee_bps: u16,
    pub voting_period_secs: u32,
    pub quorum_bps: u16,
    pub approval_bps: u16,
    pub max_skg_mint_per_tx: u64,
    pub skg_mint_cooldown_secs: u32,
    pub allocation_finalize_delay_secs: u32,
    pub treasury_reinvest_cooldown_secs: u32,
    pub dao_parameter_update_cooldown_secs: u32,
}

#[event]
pub struct AllocationProposalClosed {
    pub proposal: Pubkey,
    pub strategy: Pubkey,
    pub proposer: Pubkey,
    pub status: u8,
    pub asset_count: u8,
    pub yes_weight: u64,
    pub no_weight: u64,
}

#[event]
pub struct AllocationVoteRecordClosed {
    pub proposal: Pubkey,
    pub voter: Pubkey,
    pub weight: u64,
    pub support: bool,
}

#[error_code]
pub enum StrategyError {
    #[msg("Amount must be greater than zero.")]
    AmountMustBePositive,
    #[msg("Amount is invalid for this operation.")]
    InvalidAmount,
    #[msg("Strategy account is not authorized for this action.")]
    Unauthorized,
    #[msg("Invalid redemption fee basis points.")]
    InvalidFeeBasisPoints,
    #[msg("Basis points must be <= 10_000.")]
    InvalidBasisPoints,
    #[msg("Arithmetic overflow.")]
    ArithmeticOverflow,
    #[msg("Arithmetic underflow.")]
    ArithmeticUnderflow,
    #[msg("Not enough SOL balance in strategy vault.")]
    InsufficientStrategyLiquidity,
    #[msg("Proposal is already finalized or not active.")]
    ProposalNotActive,
    #[msg("Proposal is already finalized.")]
    ProposalAlreadyFinalized,
    #[msg("Voting period has not ended yet.")]
    VotingPeriodNotOver,
    #[msg("Proposal does not meet quorum.")]
    ProposalFailedQuorum,
    #[msg("Proposal does not meet majority requirement.")]
    ProposalFailedVotingMajority,
    #[msg("Proposal does not meet approval threshold.")]
    ProposalFailedApproval,
    #[msg("No allocations included.")]
    NoAllocationsProvided,
    #[msg("Exceeded maximum supported allocations.")]
    TooManyAssets,
    #[msg("Allocation totals must sum to 10,000 basis points.")]
    AllocationMustSumTo10000,
    #[msg("Duplicate asset declaration in proposal.")]
    DuplicateAsset,
    #[msg("No vote weight available in governance token account.")]
    InsufficientGovernanceTokens,
    #[msg("Proposal voting window is closed.")]
    VotingClosed,
    #[msg("Invalid governance token mint for voter.")]
    InvalidGovernanceMint,
    #[msg("Voting period is invalid.")]
    InvalidVotePeriod,
    #[msg("Not enough funds in DAO treasury.")]
    InsufficientTreasuryLiquidity,
    #[msg("Proposal has invalid state to be voted.")]
    ProposalWrongState,
    #[msg("SKG mint amount exceeds governance cap.")]
    MintAmountExceedsLimit,
    #[msg("SKG mint action is still in cooldown.")]
    SkgMintCooldownActive,
    #[msg("Allocation proposal finalization delay has not elapsed.")]
    AllocationFinalizeDelayActive,
    #[msg("DAO treasury reinvest action is still in cooldown.")]
    DaoTreasuryReinvestCooldownActive,
    #[msg("DAO parameter update is still in cooldown.")]
    DaoParameterUpdateCooldownActive,
    #[msg("Asset valuation count does not match current allocation count.")]
    AssetCountMismatch,
    #[msg("Reported valuation asset mismatch.")]
    AssetMismatch,
    #[msg("Proposal is not ready to be closed.")]
    ProposalNotReadyForClose,
}

pub fn proportion_ceil(value: u64, bps: u16, denominator: u32) -> Result<u64> {
    require!(denominator > 0, StrategyError::InvalidBasisPoints);
    if bps == 0 {
        return Ok(0);
    }
    let denom = u128::from(denominator);
    let prod = u128::from(value)
        .checked_mul(u128::from(bps))
        .ok_or(StrategyError::ArithmeticOverflow)?;
    let num = prod
        .checked_add(denom - 1)
        .ok_or(StrategyError::ArithmeticOverflow)?;
    let res = num
        .checked_div(denom)
        .ok_or(StrategyError::ArithmeticOverflow)?;
    u64::try_from(res).map_err(|_| StrategyError::ArithmeticOverflow.into())
}

pub fn proposal_passes(
    yes_weight: u64,
    no_weight: u64,
    skg_supply: u64,
    quorum_bps: u16,
    approval_bps: u16,
) -> Result<bool> {
    if skg_supply == 0 {
        return Ok(false);
    }
    let total_votes = yes_weight
        .checked_add(no_weight)
        .ok_or(StrategyError::ArithmeticOverflow)?;
    if total_votes == 0 {
        return Ok(false);
    }
    let required_quorum = proportion_ceil(skg_supply, quorum_bps, 10_000)?;
    let required_approval = proportion_ceil(skg_supply, approval_bps, 10_000)?;
    Ok(total_votes >= required_quorum
        && yes_weight > no_weight
        && yes_weight >= required_approval)
}

pub fn available_lamports(account: &AccountInfo, rent: &Rent) -> u64 {
    account
        .lamports()
        .saturating_sub(rent.minimum_balance(account.data_len()))
}

fn transfer_pda_lamports(
    from: &AccountInfo,
    to: &AccountInfo,
    amount: u64,
    rent: &Rent,
) -> Result<()> {
    let available = available_lamports(from, rent);
    require!(
        available >= amount,
        StrategyError::InsufficientStrategyLiquidity
    );
    let mut from_lamports = from.try_borrow_mut_lamports()?;
    let mut to_lamports = to.try_borrow_mut_lamports()?;
    **from_lamports = (**from_lamports)
        .checked_sub(amount)
        .ok_or(StrategyError::ArithmeticUnderflow)?;
    **to_lamports = (**to_lamports)
        .checked_add(amount)
        .ok_or(StrategyError::ArithmeticOverflow)?;
    Ok(())
}

pub fn recompute_total_nav(vault_lamports: u64, offchain_nav_lamports: u64) -> Result<u64> {
    vault_lamports
        .checked_add(offchain_nav_lamports)
        .ok_or(StrategyError::ArithmeticOverflow.into())
}

pub fn calculate_shares_for_deposit(
    deposit_lamports: u64,
    current_shares: u64,
    current_nav: u64,
) -> Result<u64> {
    if current_shares == 0 {
        return Ok(deposit_lamports);
    }
    require!(
        current_nav > 0,
        StrategyError::InsufficientStrategyLiquidity
    );

    // Round down on deposit so small deposits cannot mint free rounded-up shares.
    let numerator = u128::from(deposit_lamports)
        .checked_mul(u128::from(current_shares))
        .ok_or(StrategyError::ArithmeticOverflow)?;
    let denominator = u128::from(current_nav);
    let shares = numerator
        .checked_div(denominator)
        .ok_or(StrategyError::ArithmeticOverflow)?;
    u64::try_from(shares).map_err(|_| StrategyError::ArithmeticOverflow.into())
}

pub fn shares_to_gross_lamports(shares: u64, total_shares: u64, total_nav: u64) -> Result<u64> {
    require!(
        total_shares > 0,
        StrategyError::InsufficientStrategyLiquidity
    );
    let numerator = u128::from(shares)
        .checked_mul(u128::from(total_nav))
        .ok_or(StrategyError::ArithmeticOverflow)?;
    let denominator = u128::from(total_shares);
    let gross = numerator
        .checked_div(denominator)
        .ok_or(StrategyError::ArithmeticOverflow)?;
    u64::try_from(gross).map_err(|_| StrategyError::ArithmeticOverflow.into())
}

fn assert_cooldown_elapsed(
    last_action_at: i64,
    cooldown_secs: u32,
    now: i64,
    err: StrategyError,
) -> Result<()> {
    if cooldown_secs == 0 || last_action_at == 0 {
        return Ok(());
    }

    let next_allowed = last_action_at
        .checked_add(i64::from(cooldown_secs))
        .ok_or(StrategyError::ArithmeticOverflow)?;
    if now < next_allowed {
        return Err(err.into());
    }
    Ok(())
}

fn assert_delay_elapsed(
    start_timestamp: i64,
    delay_secs: u32,
    now: i64,
    err: StrategyError,
) -> Result<()> {
    if delay_secs == 0 {
        return Ok(());
    }

    let earliest = start_timestamp
        .checked_add(i64::from(delay_secs))
        .ok_or(StrategyError::ArithmeticOverflow)?;
    if now < earliest {
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deposit_rounds_down_preventing_dust_vault_drain() {
        // 100 shares backed by 1,000,000 lamports => 1 share costs 10,000 lamports.
        // A 1-lamport deposit MUST yield 0 shares (not 1 via ceil), preventing vault drain.
        let shares = calculate_shares_for_deposit(1, 100, 1_000_000).unwrap();
        assert_eq!(shares, 0);

        // A 19,999-lamport deposit yields 1 share (floor), not 2.
        let shares2 = calculate_shares_for_deposit(19_999, 100, 1_000_000).unwrap();
        assert_eq!(shares2, 1);

        // Initial deposit when total_shares == 0 mints 1:1.
        assert_eq!(calculate_shares_for_deposit(50_000, 0, 0).unwrap(), 50_000);

        // Non-zero shares with zero NAV fails closed instead of minting arbitrary 1:1 shares.
        assert!(calculate_shares_for_deposit(1_000, 100, 0).is_err());
    }

    #[test]
    fn shares_to_gross_lamports_rejects_zero_total_shares_and_rounds_down() {
        assert!(shares_to_gross_lamports(1, 0, 1_000).is_err());
        assert_eq!(shares_to_gross_lamports(1, 3, 10).unwrap(), 3);
    }

    #[test]
    fn proportion_ceil_handles_zero_denominator_and_overflow_safely() {
        assert!(proportion_ceil(100, 500, 0).is_err());
        assert_eq!(proportion_ceil(100, 0, 10_000).unwrap(), 0);
        assert_eq!(proportion_ceil(101, 5_000, 10_000).unwrap(), 51);
        assert!(proportion_ceil(u64::MAX, 20_000, 10_000).is_err());
    }

    #[test]
    fn proposal_passes_blocks_rejection_of_winning_proposals_and_requires_strict_majority() {
        // Winning proposal: 60% yes, 10% no, quorum 50%, approval 50% -> passes (cannot be rejected).
        assert!(proposal_passes(600, 100, 1_000, 5_000, 5_000).unwrap());
        // Tied 50/50 does NOT pass strict majority.
        assert!(!proposal_passes(500, 500, 1_000, 5_000, 5_000).unwrap());
        // Zero SKG supply never passes.
        assert!(!proposal_passes(0, 0, 0, 0, 0).unwrap());
        // Below quorum fails.
        assert!(!proposal_passes(400, 0, 1_000, 5_000, 3_000).unwrap());
    }
}
