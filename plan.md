# Production Readiness Plan (SukukCoin)

## Immediate Priority: On-Chain Program Hardening
- Add explicit governance constraints for SKG minting (per-tx cap, cooldown, optional admin role structure).
- Add execution delay/cooldown for sensitive DAO actions (allocation finalize, treasury reinvest, admin parameter updates).
- Add cleanup paths for proposal and vote records.
- Tighten instruction/account validation and invariants with stronger constraints.
- Add on-chain tests for negative cases: duplicate proposals/votes, invalid allocations, unauthorized mint, cooldown bypass, stale proposal lifecycle.

## Off-Chain Execution Hardening
- Replace mock adapters with real DEX/perp integrations.
- Add deterministic execution sequencing, idempotency, and replay protection.
- Add guardrails: max slippage, min liquidity, max drawdown/circuit breakers.
- Build monitoring and alerting (funding spikes, failed txs, treasury drift, oracle staleness).

## Accounting & Protocol Features
- Move from 1:1 SKC model to NAV-aligned mint/redemption accounting.
- Track per-asset valuation and weighted exposure metadata for governance allocations.
- Separate treasury accounting from operational reserve and introduce payout policy.
- Add RWA onboarding process with governance approval + oracle source policy.

## Operational Readiness
- Security review, threat model, and signer/risk hardening (HSM/KMS path).
- CI: lint, tests, simulation, and deterministic deployment checks.
- Define emergency pause/upgrade/rollback procedure and deployment runbook.
- Plan for audit scope and external signer/validator checklist.

## Sequence to Execute
1. **Program hardening (this pass)**
   - **Status: implemented** (SKG mint cap/cooldown, proposal/reinvest/parameter delays, close/recovery instructions).
   - SKG mint caps/rate limits + cooldowns.
   - Governance action delay (allocation finalization + treasury operations).
   - Close/recovery instructions for proposal and vote accounts.
2. **Executor integration**
   - **Status: implemented**
   - Added configurable Jupiter and Drift adapters for live/external execution.
   - Implemented idempotency, stale sample guard, circuit breaker, max cycle loss, and drawdown gating.
   - Added dry-run-safe Drift configuration and execution-state persistence file.
   - Added swap/perp guardrail reporting points via runner/reporter.
   - Left placeholders for next iteration: min-liquidity checks and full metrics/alerting integration.
3. NAV accounting + valuation pipeline.
   - **Status: implemented**
   - Reworked issue/redeem to mint and burn SKC based on total NAV.
   - Added treasury fee accounting tied to gross NAV payout.
   - Added per-asset off-chain valuation reporting with allocation alignment checks and NAV reconciliation.
   - Added NAV state fields for vault/off-chain valuation and last snapshot tracking.
4. End-to-end integration tests and dry-run on devnet.
   - **Status: implemented**
   - Added deterministic cycle-level runner tests for threshold gating, stale sample handling, and state persistence.
   - Added bounded execution mode (`--max-cycles`) so local/offline runs can be scripted and assertable.
   - Added fixture funding server (`bots/executor/scripts/funding_server.py`) and runbook (`docs/end_to_end_integration.md`) covering local dry-run, executor tests, and Devnet dry-run prerequisites.
5. Security hardening and audit handoff.

## Build Plan: Last 3 Features (with E2E deferred)

### Scope
- Items 3, 4, 5 from the execution sequence will be advanced next.
- End-to-end Devnet execution and signed-chain e2e regression remain blocked on environment readiness.

### Feature 1: NAV Accounting & Protocol Feature Continuation (3 tasks)
1. Add on-chain invariant tests for NAV math edge cases in `issue_shares`, `redeem_shares`, and allocation replay.
2. Add per-asset valuation validation for partial updates and stale timestamps.
3. Add a payout policy switch and document when treasury reinvest is allowed versus retained as reserve.

### Feature 2: End-to-End Readiness (without live E2E)
1. Implement adapter hardening: retry policy, timeout, request signing placeholders, response schema validation for swap and perp adapters.
   - **Status: implemented** in `bots/executor/src/adapters/swap.rs` and `bots/executor/src/adapters/perp.rs`.
2. Add replay protection for cycle execution using `(market, observed_unix_secs)` dedupe keys in executor state.
   - **Status: implemented** in `bots/executor/src/runner.rs` with tests in `run_once` duplicate-observation case.
3. Expand local runner tests to cover non-idempotent failure modes (duplicate sample, API timeout, malformed payload, and funding stale rollback).
   - **Status: partially implemented**
     - duplicate observation replay test added
     - stale-sample persistence regression covered
     - malformed payload tests added at adapter parser level
     - API timeout/retry behavior still pending
4. Keep Devnet/live E2E dry-run blocked until stable chain-tooling is available; preserve `docs/end_to_end_integration.md` with "TODO when environment is online".

### Feature 3: Security, Ops, and Launch Readiness
1. Add a minimal `main`net safety checklist and operational runbook for pause, rollback, and key management.
2. Add CI jobs for `cargo fmt`, `cargo test`, and static checks for `programs/sukukcoin` plus `bots/executor`.
3. Add negative test coverage for governance constraints: duplicate proposal/vote lifecycle, unauthorized paths, cooldown bypass, and invalid allocation sums.
4. Prepare an audit packet index: instruction spec, threat-model notes, and account graph assumptions.

### Completion Definition (for this pass)
- Feature 1 and Feature 2 should produce deterministic local test passes and clean compile/test targets for changed crates.
- Feature 3 should provide reproducible CI gates plus concrete security hardening evidence.
- Full end-to-end network execution remains explicitly out-of-band and can be resumed later without reworking local test and hardening work.
