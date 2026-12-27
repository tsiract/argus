# Argus Plans

The build plan for Argus, phase by phase. Each phase is a **shippable slice**: it compiles,
it is tested, and it leaves the workspace strictly more capable than before. Phases are
ordered so that each one's dependencies already exist.

| Plan | Theme | Status |
|---|---|---|
| [00-roadmap.md](00-roadmap.md) | The whole arc, milestones, definitions of done | — |
| [01-phase-foundation.md](01-phase-foundation.md) | Core types, crypto, config, CI/Docker | **done** |
| [02-phase-storage.md](02-phase-storage.md) | Capacity guard, CAS, erasure, PoSt/PoR/PoRep | **done** |
| [03-phase-index-crawl.md](03-phase-index-crawl.md) | Shard map, inverted/forward index, frontier, PoC | **done** |
| [04-phase-query.md](04-phase-query.md) | Scatter-gather, verification, ranking, HTTP API | **done** |
| [05-phase-consensus-econ.md](05-phase-consensus-econ.md) | Committee, snapshots, ledger, metering, staking | **done** |
| [06-phase-reputation-bootstrap.md](06-phase-reputation-bootstrap.md) | Scoring, weighted selection, phase ramps | **done** |
| [07-phase-hardening.md](07-phase-hardening.md) | Rate limiting, determinism, fuzzing, observability, devnet, frozen params, audit | **done** |
| [07-backlog.md](07-backlog.md) | Deferred ideas, open questions, research | living |
| [08-post-v1-priorities.md](08-post-v1-priorities.md) | After v1: ship the wire (libp2p) ✓, discovery ✓, resource knobs ✓, then serving loop + protocol gaps (P8), economy bootstrap, mobile, hardening | in progress (P1–P3 shipped) |

## How to read a plan

Each phase file follows the same shape:

- **Goal** — the one sentence that defines success.
- **Deliverables** — concrete artifacts (files, types, endpoints).
- **Tasks** — a checklist, ordered by dependency.
- **Definition of done** — the observable condition that closes the phase.
- **Risks** — what could make it fail, and the mitigation.

## Conventions

- `[x]` done, `[ ]` todo, `[~]` partially done.
- Every task names the crate it lands in.
- Every phase ends green: `make lint && make test`.
