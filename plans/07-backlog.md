# Backlog

Living list of **deferred work, open questions, and research** — the long tail that is *not* on the
post-v1 critical path. Anything ordered and near-term lives in a phase plan
([01](01-phase-foundation.md)–[07](07-phase-hardening.md)) or, after v1, in
[08-post-v1-priorities.md](08-post-v1-priorities.md) (P1–P8). Items graduate from here into a phase
plan when they become necessary; **shipped** entries are struck through and kept for the record.

> Nothing here blocks the v1 arc (01–07, `72 / 72`). The post-v1 slices that *are* committed — the
> faucet (P4), the mobile client (P5), hoster observability (P6), network hardening (P7), and the
> node serving loop + open protocol gaps (P8) — are tracked in [08](08-post-v1-priorities.md) and
> are **referenced, not repeated**, here.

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
- ~~**Cross-crawler PoC resolver** — the two-crawler disagreement / challenge window.~~
      Promoted to [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps);
      PoC *signature* admission already ships.

## Storage

- ~~**On-disk store** — replace the in-memory `BTreeMap` CAS with a crash-safe file store +
  manifest.~~
      Shipped: [`disk.rs`](../crates/argus-storage/src/disk.rs) (crash-safe on-disk CAS + manifest);
      [`cas.rs`](../crates/argus-storage/src/cas.rs) stays the in-memory reference.
- **Erasure placement** — spread `10+4` shards across distinct peers; repair on loss.
- **Compaction / GC** — reclaim space from superseded index generations.
- **Hardware floor** — reason about the minimum hoster hardware for PoRep sealing cost.
- **Merkle persistence** — [`merkle.rs`](../crates/argus-core/src/merkle.rs) is an in-memory
  reference tree; a production node persists committed roots/siblings rather than rebuilding.

## Index & crawl

- **Shard splitting** for hot terms; rebalancing when a shard outgrows a hoster.
- **Edge caps** per document; pruning low-trust edges to bound graph size.
- **Crawl politeness** — `robots.txt` is honored per-crawler
  ([`robots.rs`](../crates/argus-crawler/src/robots.rs) + [`crawl_gate.rs`](../crates/argus-api/src/crawl_gate.rs));
  still open is a **shared/global frontier** so independent crawlers do not hammer the same host.
- **Dedup at scale** — content-hash dedup is O(1) but metadata dedup needs design.

## Query & ranking

- ~~**Trust(d) formal spec** — pin the exact content-anchored graph function + damping.~~
      Pinned: see `docs/ranking.md` §5 and `argus-query/src/trust.rs` (damped, min–max-normalized).
      Shipped: `damp_by_stake_and_reputation`, `TrustGraph::rank_damped`, and
      `rank_damped_trust` (`crates/argus-query/src/trust.rs`) — the network-level
      stake/reputation damping of §6, pure and tested (an honest staked node keeps its trust,
      a cheap Sybil is damped toward zero, and the damped order sinks a cheap Sybil below an
      honest page that had higher raw trust).
- **Query privacy** — `query_id` linkability; consider oblivious/blinded queries.
- **Latency SLOs** — define p50/p99 targets and the committee `k` that meets them.
- **Client library** — a typed Rust/TS client for agents beyond raw HTTP (overlaps
  [08 · P5](08-post-v1-priorities.md) shape A/B/C).
- **Relevance evals** — a public, reproducible ranking benchmark.

## Consensus & economics

- **Stake caps / diminishing returns** so a whale cannot dominate sampling.
- **Fee model** — storage vs. retrieval split; protocol-fixed vs. free-market margin. The
  **split itself is settled in [08 · P4](08-post-v1-priorities.md)**; this keeps the residual
  *economic* question (free-market margin) open.
- ~~**Subsidy taper curve** — the exact shape from Genesis to Mature.~~
      Shipped: [`epoch_emission`](../crates/argus-econ/src/token.rs) — Genesis flat, Growth
      halving (`HALVING_INTERVAL_EPOCHS`), Mature asymptotic tail (`MATURE_TAIL_DIVISOR`);
      cap-bounded, ≥100-year horizon.
- **Dispute windows** — async settlement deadlines before a slash is final.
- **Governance** — parameter change mechanism within hard bounds (no VM; likely
  committed-parameter epochs).
- **Payment channels** — off-chain micro-payments for high-frequency retrieval.
- ~~**Commit-signature verification** — `Committee::verify_commit` should check the signature bytes,
  not only the signer-ID quorum.~~
      **Shipped** ([08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps)):
      `verify_commit` now verifies each co-signer's bytes over the commit digest
      ([lib.rs](../crates/argus-consensus/src/lib.rs)).
- ~~**Epoch seed generation** — an unpredictable committee/challenge seed.~~
      Promoted to [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps).
- ~~**BFT round protocol** — propose/vote/commit behind the existing quorum math.~~
      Promoted to [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps).

## Networking

- ~~**libp2p backend** — QUIC + gossipsub + Kademlia behind the existing feature flag.~~
      Shipped: [`libp2p_transport.rs`](../crates/argus-net/src/libp2p_transport.rs) (P1) with
      Kademlia provider records + DNS seeds (P2), behind the `libp2p` feature.
- ~~**Node serving half** — the daemon's per-request `Query` / `Challenge` / `CrawledDoc` handlers.~~
      Promoted to [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps).
- **NAT traversal** — relay/DCUtR for home hosters.
- **DHT sizing** — the DHT ships. Provider-record caps shipped in slice 23, and
  routing-table staleness on connection close shipped in slice 29 (`kad.remove_peer` in
  the `ConnectionClosed` arm). Routing-table *diversity* (per-subnet spread inside
  Kademlia) remains research.
- **Shared crawl frontier** — a frontier shared by concurrent crawlers: dedup by URL hash
  plus a per-host minimum interval so they do not double-fetch or hammer a host.
  **Shipped:** `SharedFrontier` in `argus-crawler` (tested with two crawlers over 25 URLs),
  and wired into `/crawl` with `workers > 1` (parallel crawl test: 4 workers, 5 pages, each
  fetched once). Still open: a networked/shared coordination backing for cross-process
  frontiers.
  **Shipped:** the Kademlia `MemoryStore` is built with explicit caps
  (`dht_store_config` / `KAD_MAX_*`: `max_records` 4096, `max_providers_per_key` 64,
  `max_provided_keys` 4096) instead of the silent defaults, and
  `the_dht_store_caps_are_enforced` proves the bounds hold (a 3rd record is refused; a 3rd
  provider for a full key is dropped). Routing-table diversity remains open.
  at scale (partly [08 · P7](08-post-v1-priorities.md)).
- **DoS surface** — the `argus-api` HTTP surface is rate-limited per client
  ([`ratelimit.rs`](../crates/argus-api/src/ratelimit.rs)); the transport limits are
  [08 · P7](08-post-v1-priorities.md).

## Security & correctness

- **External audit before mainnet** — the repo-side readiness packet is done
  ([security.md §11](../docs/security.md)); engaging the reviewer is out-of-band.
- ~~**Fuzzing** — wire decoding, Merkle verification, ledger arithmetic.~~
      Shipped: [`argus-core/tests/fuzz.rs`](../crates/argus-core/tests/fuzz.rs),
      [`argus-econ/tests/fuzz.rs`](../crates/argus-econ/tests/fuzz.rs); runs under `make test`.
- ~~**Cross-node determinism tests** — committee selection and ranking must match exactly.~~
      Shipped: `argus-reputation/tests/determinism.rs`, `argus-query/tests/determinism.rs`.
- **Formal model** — the safety/liveness argument under `f < ⅓`.

## Developer experience

- ~~**Config files** — TOML/JSON loading + env merge in `argus-node`.~~
      Shipped: [`config.rs`](../crates/argus-core/src/config.rs) `from_toml`/`from_json` + CLI/env
      overlay in [`argus-node`](../crates/argus-node/src/main.rs).
- **Observability** — `GET /metrics` (JSON runtime counters) and `argus doctor` ship
  ([07-phase-hardening.md](07-phase-hardening.md)); a Prometheus exposition format ships too
  (`GET /metrics/prom` on the query-role API, the live counters as Prometheus text format
  `text/plain; version=0.0.4`, tested end to end). Span instrumentation also ships: the
  `/search` handler and the shared answer path run inside `search` / `answer_query` spans, so
  the log shows a span tree today (verified live). The OTel export ships too: behind the
  `otel` feature, `init_tracing` builds an OTLP/HTTP span exporter pointed at
  `OTEL_EXPORTER_OTLP_ENDPOINT` and a `tracing_opentelemetry` layer, so the span tree is
  exported to a collector (verified live against a collector that received the
  `POST /v1/traces` batch). A test proves a traced span is exported
  (`otel_tests::a_traced_span_is_exported`). The default build stays logs-only and
  dependency-light.
- ~~**Local devnet** — one command to spin N nodes with a shared genesis.~~
      Shipped: `make devnet` — now a two-process real-QUIC `SnapshotCommit` exchange
      ([`scripts/devnet.sh`](../scripts/devnet.sh)).
- **Snapshot/restore** — export/import node state for fast bootstrap.
  **Shipped:** `GET /snapshot` / `POST /restore` on the API index; the engine stores
  each doc's body and re-indexes it with deterministic ids, so a restored index is
  faithful and reproducible. (Feed scheduler + reputation book are live state and not
  included.) Still open: snapshotting the full node (storage/erasure + consensus state),
  not just the searchable content index.
- **One-command join** — a wizard that mints the key, stakes, and starts the node
  ([hosting.md §What we'd improve](../docs/hosting.md)).

## Research (further out)

- **Verifiable ranking proofs** — can a consumer get a *succinct proof* of the full ranked
  list, not just per-hit inclusion?
- **Incentive-compatible crawl scheduling** — pay for coverage, not duplication.
- **Reputation without identity** — zero-knowledge participation history.
- **Query-result caching market** — paid, verifiable caches of popular queries.
- **Mobile opportunistic hosting** — best-effort host mode exempt from PoSt slashing
  ([08 · P5](08-post-v1-priorities.md); [mobile.md](../docs/mobile.md)).

## In-tree `TODO`s → where they are tracked

Every `TODO(...)` marker in the source maps to a plan entry, so no marker is orphaned:

| Marker | Location | Tracked in |
|---|---|---|
| `TODO(host)` — Query/Challenge/`CrawledDoc` handlers | [`argus-node/src/main.rs`](../crates/argus-node/src/main.rs) | [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps) — **shipped** (slices 12–16) |
| `TODO(api)` — serve the query-role API | [`argus-node/src/main.rs`](../crates/argus-node/src/main.rs) | [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps) — **shipped** (slice 6, vehicles [08 · P6](08-post-v1-priorities.md)) |

The `TODO(host)`/`TODO(api)` markers are resolved; the two remaining `TODO(...)` mentions in
the source are historical notes (a doc comment saying the gap "was a TODO made real", and a
test-only accessor). Nothing is an orphaned marker.
