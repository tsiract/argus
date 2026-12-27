# Argus Plans

The build plan for Argus, phase by phase. Each phase is a **shippable slice**: it compiles,
it is tested, and it leaves the workspace strictly more capable than before. Phases are
ordered so that each one's dependencies already exist.

| Plan | Theme | Status |
|---|---|---|
| [00-roadmap.md](00-roadmap.md) | The whole arc, milestones, definitions of done | — |
| [01-phase-foundation.md](01-phase-foundation.md) | Core types, crypto, config, CI/Docker | **mostly done** |
| [02-phase-storage.md](02-phase-storage.md) | Capacity guard, CAS, erasure, PoSt/PoR/PoRep | partial |
| [03-phase-index-crawl.md](03-phase-index-crawl.md) | Shard map, inverted/forward index, frontier, PoC | partial |
| [04-phase-query.md](04-phase-query.md) | Scatter-gather, verification, ranking, HTTP API | partial |
| [05-phase-consensus-econ.md](05-phase-consensus-econ.md) | Committee, snapshots, ledger, metering, staking | partial |
| [06-phase-reputation-bootstrap.md](06-phase-reputation-bootstrap.md) | Scoring, weighted selection, phase ramps | partial |
| [07-backlog.md](07-backlog.md) | Deferred ideas, open questions, research | living |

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
