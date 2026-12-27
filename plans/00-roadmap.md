# Roadmap

> Own the index. Prove the answer. Get paid for the truth.

Argus is built in **seven phases**, each a shippable slice. The ordering is deliberate:
proofs before payment, storage before query, query before consensus, consensus before
reputation tuning.

```
 01 Foundation ──▶ 02 Storage ──▶ 03 Index+Crawl ──▶ 04 Query
      │                                                  │
      └──────────────────────────────────────────────────┘
                          ▼
                05 Consensus + Econ ──▶ 06 Reputation + Bootstrap ──▶ 07 Hardening/Mainnet
```

## Milestones

| M | Name | Ships | Gates on |
|---|---|---|---|
| **M0** | Skeleton | workspace builds, CI green, Docker image, CLI/API stubs | `make lint && make test` |
| **M1** | Local storage | capacity guard, CAS, erasure, PoSt/PoRep/PoR verifiers | proof unit tests |
| **M2** | Local index | shard map, inverted+forward index, crawler frontier, PoC verify | index tests |
| **M3** | Local query | scatter-gather over `MockNetwork`, verification + re-rank, `/search` returns real hits | query e2e |
| **M4** | Local economy | ledger, metering, staking/slashing, epoch snapshot, committee quorum | econ/consensus tests |
| **M5** | Reputation | scoring + stake-weighted sampling, phase ramp logic | selection tests |
| **M6** | Testnet | libp2p transport, multi-node cluster, public testnet, parameter study | adversarial sim |
| **M7** | Mainnet | audits, frozen params, launch | external audit |

## Current status

- **M0 — largely complete.** Workspace, crates, CI, Docker, Makefile, docs, white paper.
- **M3 (query) — loop wired.** Scatter → verify → re-rank runs end-to-end over `MockNetwork`
  (tests in `argus-query`, observable in `argus-node`'s boot `demo_query`); the content-anchored
  `Trust(d)` term is implemented in the local engine. `argus-cli query`, caching, and latency
  tuning remain.
- **M1, M2, M4, M5 — scaffolds present.** Every crate has tested primitives; the remaining
  work is the libp2p transport and the service loops that join them.
- **M6–M7 — not started.**

## Definition of done (project)

Argus is "done" for v1 when:

1. Two independent operators can each run a node and a third can search across them.
2. Every returned hit is **provable** (Merkle), and a lying hoster is **slashed** by a
   deterministic check — demonstrated in an adversarial simulation.
3. Ranking is recomputed client-side and a documented link-farm attack **fails** to move
   the top result.
4. The network runs Genesis→Growth→Mature transitions under simulated peer growth without
   a soundness regression.
5. The white paper's parameters are frozen and the code matches them.

## Cross-cutting principles (apply to every phase)

- **Proof ⇒ penalty.** Any new proof must name its slash condition.
- **Verify, don't trust.** Consumers re-check; hosters never assert truth.
- **No VM.** Disputes are deterministic proof checks, never arbitrary code.
- **Green gates.** No phase closes without `make lint && make test`.
- **No new deps without a reason.** Prefer the workspace's existing set.

## Sequencing rationale

- Proofs (M1–M2) precede payment (M4) because you cannot pay for work you cannot verify.
- Storage (M1) precedes index (M2) because the index is *stored* content.
- Index precedes query (M3) because there is nothing to scatter-gather without it.
- Consensus (M4) precedes reputation tuning (M5) because selection needs a committed seed.
- Reputation precedes testnet (M6) because a public network needs capture resistance.

## Risk register

| Risk | Phase | Mitigation |
|---|---|---|
| Cold start (too few peers) | 06 | phase ramp ([docs/bootstrap](../docs/bootstrap/cold-start.md)) |
| Committee capture | 05–06 | sampling not top-N; unpredictable seed |
| Spam/storage fraud | 02 | PoSt + capacity guard + slash |
| Query latency blowup | 04 | committee `k`, async, min-agreement |
| Scope creep (VM, contracts) | all | explicit "no VM" principle |
| libp2p churn | 06 | transport behind `PeerNetwork` trait |
