# End-to-End Integration Runbook

## 1) Executor dry-run smoke test (local)

Use only mock adapters first so execution is fully deterministic.

1. Start funding fixture server (terminal A):
   ```bash
   python bots/executor/scripts/funding_server.py --port 8787 --sequence 15,15,5,-8,22
   ```
2. Run one bounded dry-run cycle batch (terminal B):
   ```bash
   cargo run -p sukuk-executor -- `
     --dry-run `
     --max-cycles 5 `
     --interval-secs 1 `
     --funding-threshold-bps 10 `
     --funding-feed http://127.0.0.1:8787/funding `
     --swap-adapter mock `
     --perp-adapter mock `
     --execution-state-path .\\tmp-exec-state.json
   ```
3. Validate outcomes:
   - Verify printed cycle lines show only `funding_bps >= threshold` paths trigger swap/perp.
   - Confirm `.tmp-exec-state.json` exists and contains `last_funding_bps` updates plus `last_skip_reason` for non-qualifying samples.

## 2) Executor integration test command

From a clean build:
```bash
cargo test -p sukuk-executor --tests
```

This validates:
- threshold gating
- stale funding rejection
- state persistence on each branch
- guardrail and pause handling wiring in `run_once`

## 3) Devnet dry-run sweep (mock adapters first)

1. Build and ensure the on-chain program is deployable:
   ```bash
   cargo build --workspace
   anchor build
   ```
2. Configure environment:
   - `RPC` and `wallet` in `~/.config/solana/id.json`
   - Keep `--dry-run` enabled for every run
3. Run:
   ```bash
   cargo run -p sukuk-executor -- `
     --dry-run `
     --max-cycles 1 `
     --interval-secs 1 `
     --funding-feed https://your-funding-oracle.example/funding `
     --swap-adapter mock `
     --perp-adapter mock `
     --rpc-url https://api.devnet.solana.com
   ```

## 4) Planned next hardening step

Replace mock adapters with signed exchange adapters and rerun section 1 with short intervals to complete end-to-end coverage.
