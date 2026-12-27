# Argus Documentation

Deep-dive references for the Argus protocol. Start with the
[white paper](../WHITEPAPER.md) for the whole picture, then use these for detail.

| Document | Covers |
|---|---|
| [requirements.md](requirements.md) | Minimum CPU/RAM/disk/network to build and run each role; ports; Docker |
| [architecture.md](architecture.md) | Crate map, data flow, wire types, how the pieces compose |
| [diagrams.md](diagrams.md) | Picture-first map: crate graph, transport seam, connection, query proof, earning, epoch, phases |
| [security.md](security.md) | Security model, threat model, and an honest shipped-vs-designed posture |
| [consensus.md](consensus.md) | Epoch snapshot, BFT committee, quorum, why no VM |
| [ranking.md](ranking.md) | Scatter-gather, proof verification, BM25 + content-anchored trust, anti-manipulation |
| [economics.md](economics.md) | OBOL, earning, staking/slashing, metering, self-dealing exclusion, emission |
| [bootstrap/cold-start.md](bootstrap/cold-start.md) | The few-peers problem and the Genesis→Growth→Mature ramp |
| [bootstrap/joining-and-sync.md](bootstrap/joining-and-sync.md) | Genesis identity, discovery (seeds/DNS/DHT), initial snapshot download, staying in sync, storage model, crawl scheduling |
| [protocols/](protocols/README.md) | The `Proof-of-*` family: PoC, PoRep, PoSt, PoR |

## Conventions

- `ARGUS/1` refers to wire `PROTOCOL_VERSION = 1`
  ([lib.rs](../crates/argus-core/src/lib.rs)).
- All hashes are **BLAKE3-256** unless stated otherwise.
- `k` denotes committee size; defaults 3 / 7 / 15 by phase.
- OBOL amounts are in **micro-OBOL** (`1 OBOL = 1_000_000 µOBOL`) unless prefixed with
  "OBOL".
