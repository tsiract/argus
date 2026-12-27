# Backlog

Living list of deferred work, open questions, and research. Nothing here blocks M0–M5;
items graduate into a phase plan when they become necessary.

## Protocol & proofs

- **Freshness claims for PoC** — a crawler that re-fetches once should not claim
  freshness forever; add a recency bound tied to the crawl reward.
- **Dynamic-page canonicalization** — formalize the tolerance window per cache headers.
- **PoSt sampling density** — quantify the "hold a fraction, bet on not being asked"
  attack and set sampling so it is uneconomical.
- **Partial-availability grace** — distinguish transient network blips from true faults
  before slashing.
- **Tombstones & expiry** — provable removal of documents and edges.
- **Proof aggregation** — batch many Merkle proofs into one for cheaper verification.

## Storage

- **On-disk store** — replace the in-memory `BTreeMap` CAS with a crash-safe file store +
  manifest ([02-phase-storage.md](02-phase-storage.md)).
- **Erasure placement** — spread `10+4` shards across distinct peers; repair on loss.
- **Compaction / GC** — reclaim space from superseded index generations.
- **Hardware floor** — reason about the minimum hoster hardware for PoRep sealing cost.

## Index & crawl

- **Shard splitting** for hot terms; rebalancing when a shard outgrows a hoster.
- **Edge caps** per document; pruning low-trust edges to bound graph size.
- **Crawl politeness** — robots, rate limits, and a shared frontier to avoid hammering.
- **Dedup at scale** — content-hash dedup is O(1) but metadata dedup needs design.

## Query & ranking

- ~~**Trust(d) formal spec** — pin the exact content-anchored graph function + damping.~~
      Pinned: see `docs/ranking.md` §5 and `argus-query/src/trust.rs` (damped, min–max-normalized).
      Network-level stake/reputation damping still open.
- **Query privacy** — `query_id` linkability; consider oblivious/blinded queries.
- **Latency SLOs** — define p50/p99 targets and the committee `k` that meets them.
- **Client library** — a typed Rust/TS client for agents beyond raw HTTP.
- **Relevance evals** — a public, reproducible ranking benchmark.

## Consensus & economics

- **Stake caps / diminishing returns** so a whale cannot dominate sampling.
- **Fee model** — storage vs. retrieval split; protocol-fixed vs. free-market margin.
- ~~**Subsidy taper curve** — the exact shape from Genesis to Mature.~~
      Shipped: [`epoch_emission`](../crates/argus-econ/src/token.rs) — Genesis flat, Growth
      halving (`HALVING_INTERVAL_EPOCHS`), Mature asymptotic tail (`MATURE_TAIL_DIVISOR`);
      cap-bounded, ≥100-year horizon.
- **Dispute windows** — async settlement deadlines before a slash is final.
- **Governance** — parameter change mechanism within hard bounds (no VM; likely
  committed-parameter epochs).
- **Payment channels** — off-chain micro-payments for high-frequency retrieval.

## Networking

- **libp2p backend** — QUIC + gossipsub + Kademlia behind the existing feature flag.
- **NAT traversal** — relay/DCUtR for home hosters.
- **DHT sizing** — provider records for shards at scale.
- **DoS surface** — request-rate limits at the API and the transport.

## Security & correctness

- **External audit** before mainnet.
- **Fuzzing** — wire decoding, Merkle verification, ledger arithmetic.
- **Cross-node determinism tests** — committee selection and ranking must match exactly.
- **Formal model** — the safety/liveness argument under `f < ⅓`.

## Developer experience

- **Config files** — TOML/JSON loading + env merge in `argus-node`.
- **Observability** — metrics (Prometheus), traces (OTel), a `argus doctor` command.
- **Local devnet** — one command to spin N nodes with a shared genesis.
- **Snapshot/restore** — export/import node state for fast bootstrap.

## Research (further out)

- **Verifiable ranking proofs** — can a consumer get a *succinct proof* of the full ranked
  list, not just per-hit inclusion?
- **Incentive-compatible crawl scheduling** — pay for coverage, not duplication.
- **Reputation without identity** — zero-knowledge participation history.
- **Query-result caching market** — paid, verifiable caches of popular queries.
