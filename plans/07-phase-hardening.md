# Phase 07 — Hardening / Mainnet

**Goal:** close the abuse, agreement, and observability gaps that stand between a
working single node and a public, multi-operator network — so the frontier the
[security scorecard](../docs/security.md#7-how-secured-is-argus-today--the-honest-scorecard)
calls *"verifiable-storage research prototype"* becomes one that is safe to run.

**Status:** complete — slices 1–7 (**API abuse resistance**, **cross-node
determinism**, **fuzzing**, **observability**, **local devnet**, **frozen
parameters**, **external audit — repo side**) landed and tested. The independent
audit's own sign-off is the out-of-band step outside this repo.

## Deliverables

- Per-client request rate limiting at the API (the "DoS surface" gap).
- A cross-node **determinism guarantee**: committee selection and ranking are
  byte-identical on independent nodes for a fixed committed seed.
- A fuzzing harness over the untrusted-input boundaries (wire decode, Merkle
  verify, ledger arithmetic).
- Observability: a metrics surface and an `argus doctor` self-check.
- A one-command **local devnet** (N nodes, one shared genesis).
- **Frozen parameters** reconciled with the white paper.
- An **external audit** gate before mainnet (out-of-band).

## Tasks

- [x] **API abuse resistance:** per-client fixed-window rate limiting on
  `argus-api` (429 + `Retry-After`, bounded state so the limiter itself can't be
  memory-amplified) — `argus-api/src/ratelimit.rs`.
- [x] **Cross-node determinism:** assert `select_committee` and the combined rank
  are identical across independently-built nodes for a fixed seed
  (`argus-reputation` + `argus-query` integration tests) — frozen vectors in
  `argus-reputation/tests/determinism.rs` and `argus-query/tests/determinism.rs`
  lock the committee and the ranked order; the pure-multiply combined score is
  pinned bit-exactly, while the `ln`/`powf`-dependent terms lock *ordering*
  (robust to libm differences).
- [x] **Fuzzing:** a deterministic, dependency-free fuzz harness over the
  untrusted-input boundaries — wire decoding and Merkle verification
  (`argus-core/tests/fuzz.rs`), ledger arithmetic (`argus-econ/tests/fuzz.rs`).
  It runs under `make test` (stable, no nightly/`cargo-fuzz`), so a panic is a
  hard CI failure. It found and drove two fixes: `verify_inclusion` panicked on
  a peer-supplied proof with >64 siblings (shift overflow — now fails closed),
  and `Ledger::mint`/`credit` accepted **negative** amounts (now rejected).
- [x] **Observability:** a `GET /metrics` endpoint on `argus-api` (runtime
  counters — requests, rate-limited, searches, faults — plus cache hits/misses/
  entries and index health), and an `argus doctor` command that verifies
  storage/index/`PeerNetwork` wiring end to end and exits non-zero on failure
  (`argus-api/src/metrics.rs`, `argus-cli` `doctor`). `/health` and `/metrics`
  are exempt from the rate limiter so an operator can always scrape a saturated
  node.
- [x] **Local devnet:** `make devnet` (or `docker compose --profile devnet up`)
  spins N `argus-api` nodes on one shared genesis and runs a scripted query across
  them. Nodes join a network through a new `--network` flag and each derives the
  same `argus_net::NetworkId`, surfaced on `/health` and `/metrics`;
  `scripts/devnet.sh` waits for health, seeds one corpus into every node, queries
  the term across the whole devnet, and asserts every node agrees on the network
  id and the top hit. *(The post-v1 P1 slice later replaced that script with a
  two-process real-QUIC test that asserts a `SnapshotCommit` exchange —
  [08-post-v1-priorities.md](08-post-v1-priorities.md).)*
- [x] **Frozen parameters:** the white paper's §15 table is now the authoritative,
  *complete* v1 set and the code matches it. Named constants were added where the
  paper specified a value the code only had inline or at call sites
  (`EPOCH_SECS` = 600 s, `QUORUM_FRACTION` = ⅔, `MAINNET_SHARD_COUNT` /
  `LOCAL_SHARD_COUNT`). The one genuine drift — the paper's `S = 2^16` against the
  code's `4096` in a `u16` count — was fixed by widening the shard *count* to
  `u32` and freezing mainnet at `2^16` (exactly the `u16` shard-id space). A
  `frozen_params` integration test in `argus-node` pins every value against the
  paper, so code ↔ paper drift is a CI failure.
- [x] **External audit — repository side complete; the review itself is out-of-band.**
  The pre-audit readiness packet is written
  ([docs/security.md §11](../docs/security.md)) — the frozen reference (`d104af3`), the in-scope
  trust-critical invariants with their entry points, the explicitly out-of-scope known gaps, and
  the exact commands to reproduce every claim (`make lint && make test`, the fuzz harness, the
  `frozen_params` pin, `make devnet`). Engaging an independent reviewer and their sign-off are
  human/process steps the maintainers initiate outside the repo; no in-repo work remains.

## Definition of done

The scorecard's *Transport*, *DoS*, and *Identity* rows no longer read "Mock" /
"no rate limiting" / "not wired"; two independently-run nodes produce identical
committee and ranking output for the same seed; the untrusted-input fuzz targets
run clean; and the white paper's parameters match the shipped constants.

## Risks

| Risk | Mitigation |
|---|---|
| Rate limiting breaks legitimate UI bursts | generous default ceiling + a `0` = disabled knob |
| Determinism drifts across platforms (float/RNG) | fixed seed + committed test vectors; assert in CI |
| Fuzzing finds a panic late | run continuously; failures are release blockers |
| Scope creep into a full BFT/transport rewrite | keep each slice small and independently shippable |
| Audit is external and slow | freeze code early; audit is a gate, not a task in the loop |
