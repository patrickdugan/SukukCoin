# SukukCoin

SukukCoin is a Rust/Anchor monorepo for a Solana-native strategy service:

- On-chain governance and accounting live in `programs/sukukcoin`
- Off-chain execution logic lives in `bots/executor`
- Strategy configuration and execution events are shared in `crates/interfaces`

Current behavior:

- `SKC` is defined as the vault share token for this strategy.
- The strategy vault currently accepts SOL and records shares as SPL mint units (`SKC`) for contributors.
- The off-chain executor reads a funding feed and, when funding exceeds threshold, triggers:
  - a swap flow to buy SOL from a DEX adapter
  - a perp flow to close/sell short exposure
  - optional profit accounting and treasury payout.

DAO governance:

- Strategy initialization creates a dedicated DAO state account (seeded by strategy PDA).
- Redemption fee is fixed at `5` basis points and is routed into the DAO treasury account.
- Governance token `SKG` is minted and used by proposal votes:
  - `create_allocation_proposal` accepts allocation snapshots in basis points.
  - proposal creators must own a non-zero SKG balance.
  - `cast_allocation_vote` records weighted SKG votes per voter.
  - `finalize_allocation_proposal` applies allocations when quorum/approval thresholds pass.
- DAO admin can tune vote period and vote thresholds with `set_dao_parameters` and can call `reinvest_dao_treasury` to push treasury SOL back into strategy vault.

Design intent:

- A one-to-one initial redemption model is implemented (1 SKC unit per lamport contributed),
  backed by the treasury vault lamports.
- The mint and accounting model is intentionally structured so future assets can be added to the
  vault valuation layer without changing user-facing token mechanics (RWA support comes later).

Implementation note: the `SKC` mint must be configured with mint authority set to the strategy PDA
(`sukuk-strategy/<authority>` seeds) so `issue_shares` and `redeem_shares` can sign mint/burn
flows.

The implementation intentionally separates protocol-specific integration (which is
exchange-dependent) behind traits so you can start with deterministic mocks and
replace them with real integrations for specific venues (Raydium, Jupiter,
Drift, etc.).

## Workspace layout

- `programs/sukukcoin`: Anchor program for strategy state + custody + payout.
- `crates/interfaces`: shared instruction/event/data types.
- `bots/executor`: async Rust strategy runner and adapter scaffold.

## Quick build

- `cargo fmt` and `cargo build --workspace`
- `cargo check -p sukuk-executor`

Run the executor in dry-run mode:

```bash
cargo run -p sukuk-executor -- --rpc-url https://api.devnet.solana.com --funding-feed https://example.com/funding --dry-run --max-cycles 1
```

For deterministic local dry-run using fixtures, use `bots/executor/scripts/funding_server.py` and `docs/end_to_end_integration.md`.

Use live adapters:

```bash
cargo run -p sukuk-executor -- \
  --swap-adapter jupiter --perp-adapter drift \
  --wallet-public-key <wallet> --perp-close-endpoint https://drift.example.com/api/close \
  --funding-feed https://your-funding-feed.example/funding
```

## Next steps

1. Add real Solana RPC keypairs and strategy state PDA initialization.
2. Replace mock adapters with additional production-ready venue-specific adapters and signing paths.
3. Add signed CPI or signed transactions from the executor for actual execution.
4. Wire wallet/UI to `issue_shares` and `redeem_shares` around the `SKC` mint.
5. Extend vault accounting to price real portfolio NAV including RWA assets.
6. Point `Anchor.toml` program ID to the finalized deployed program key.
