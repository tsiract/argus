# Phase 05 — Consensus & Economics

**Goal:** one BFT committee commits exactly one `SnapshotCommit` per epoch, OBOL flows
according to verified work, and provable faults are slashed — deterministically.

**Status:** complete. The epoch loop is wired: one `EpochLoop` settles each epoch —
slashing provable faults, converting meters to payouts, minting emission, folding a
`settlement_root`, and co-signing one `SnapshotCommit` (epoch + `index_root` + `stake_root` +
`settlement_root`, ≥⅔ quorum verified).

## Deliverables

- `Committee` with ⅔-stake quorum and commit verification.
- `SnapshotBuilder` folding shard roots into the epoch `index_root`.
- `Ledger` (mint/credit/transfer/burn), `StakeTable` (stake/slash), `MeterBook`, `Obol`.
- Epoch loop: gather meters → settle → slash → build commit → co-sign → finalize.

## Tasks

- [x] `consensus/lib.rs` — `Validator`, `Committee` (`has_quorum`, `verify_commit`),
      `is_current`.
- [x] `consensus/snapshot.rs` — `SnapshotBuilder` (fold shard roots → Merkle root).
- [x] `econ/token.rs` — `Obol`, `MICRO_PER_OBOL`, `TOTAL_SUPPLY_MICRO`,
      `GENESIS_EPOCH_SUBSIDY_MICRO`.
- [x] `econ/ledger.rs` — mint/credit/transfer/burn with overdraft rejection.
- [x] `econ/staking.rs` — `StakeTable` (`stake`, `of`, `total`, `slash`).
- [x] `econ/meter.rs` — `Meter`, `Payout`, `Rates`, `MeterBook`.
- [x] **Epoch loop:** tick → collect `Meter` events → `MeterBook::settle` →
      `Ledger` apply → fold into `settlement_root` (`argus-consensus/src/epoch.rs`):
      `EpochLoop::record` accumulates, `settle` mints the epoch emission to earners and
      returns a `Settlement` with its Merkle `root()`, `advance` rolls to the next epoch.
- [x] **Slash wiring:** PoSt/PoR/PoC faults → `StakeTable::slash` → settlement root
      (`Fault::{post_failed,por_failed,poc_conflict}`; a provable fault slashes the node's
      whole stake, recorded in the settlement and bound by its root).
- [x] **Self-dealing filter:** drop payouts where `consumer == hoster` identity
      (`MeterBook::record` ignores a `RetrievalServed` receipt whose `responder == requester`).
- [x] **Signature aggregation:** collect ≥ ⅔ committee signatures; verify before finalize
      (`EpochLoop::commit` folds the three roots via `SnapshotBuilder::finalize`, then
      `Committee::verify_commit` rejects any commit lacking quorum weight).
- [x] **Invariant tests:** `Σ balances ≤ TOTAL_SUPPLY`; no negative balances; payout
      traceability; self-consumption ⇒ zero (`argus-consensus/src/epoch.rs` tests).
- [x] Emission taper schedule keyed off `BootstrapPhase` — `token::epoch_emission`:
      Genesis flat, Growth halving every `HALVING_INTERVAL_EPOCHS`, Mature asymptotic tail
      (`remaining / MATURE_TAIL_DIVISOR`); cap-bounded, ≥100-year horizon (tested).

## Definition of done

A simulated epoch where one hoster fails PoSt and one fails PoR produces a commit whose
`settlement_root` reflects both slashes, and the ledger invariants hold.

## Risks

| Risk | Mitigation |
|---|---|
| Integer overflow in accounting | all integer µOBOL; checked ops; explicit overdraft tests |
| Float drift in quorum | quorum by **stake**, compare with exact rationals/ints |
| Settlement replay | epoch-bound commits; roots bind the state |
| Split votes | defer settlement; reads keep serving |
