# Architecture

Argus is a single Cargo workspace. Each crate owns one concern and is independently
testable. This document explains how the crates compose into a running network.

```
                 ┌──────────────────────────────────────────────┐
                 │                 argus-core                    │
                 │  ids · crypto(BLAKE3) · merkle · wire · time  │
                 │  config · error         (the shared spine)    │
                 └──────────────────────────────────────────────┘
                     ▲          ▲            ▲            ▲
        ┌────────────┘          │            │            └─────────────┐
        │                       │            │                          │
┌───────────────┐      ┌────────────────┐  ┌────────────────┐  ┌────────────────┐
│  argus-net    │      │ argus-storage  │  │  argus-index   │  │  argus-crawler │
│ transport     │      │ CAS·erasure    │  │ inverted       │  │ frontier·norm  │
│ (libp2p|mock) │      │ capacity·Po*   │  │ forward·shard  │  │ (feeds index)  │
└───────────────┘      └────────────────┘  └────────────────┘  └────────────────┘
        │                       │                    │                 │
        └───────────────┬───────┴─────────┬──────────┴─────────────────┘
                        ▼                 ▼
                ┌────────────────┐  ┌────────────────┐
                │  argus-query   │  │ argus-reputation│
                │ scatter-gather │  │ score·select    │
                │ verify·rank    │  │ (committee)     │
                └────────────────┘  └────────────────┘
                        │                 │
                        ▼                 ▼
                ┌────────────────┐  ┌────────────────┐
                │ argus-consensus│  │   argus-econ   │
                │ committee·     │  │ ledger·meter·  │
                │ snapshot·quorum│  │ stake·token    │
                └────────────────┘  └────────────────┘
                        │                 │
                        └────────┬────────┘
                                 ▼
                 ┌──────────────────────────────┐
                 │  argus-node (bin daemon)      │  wires roles together
                 │  argus-api  (bin HTTP)        │  agent-facing surface
                 │  argus-cli  (bin operator)    │  ops/inspection
                 └──────────────────────────────┘
```

## 1. The spine: `argus-core`

Everything depends on `argus-core`; it depends on almost nothing.

- **ids** ([ids.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/ids.rs)):
  `DocId` (UUIDv7), `NodeId(Hash)`, `ShardId(u16)`, `TermHash(u64)`. Term→shard mapping is
  deterministic ([`ShardId::of_term`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/ids.rs)).
- **crypto** ([crypto.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/crypto.rs)):
  `Hash` (BLAKE3-256), the `Signer` trait (concrete Ed25519 lives in the transport layer),
  and `MerkleProof`.
- **merkle** ([merkle.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/merkle.rs)):
  the single Merkle implementation used by both index and storage commitments.
- **wire** ([wire.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/wire.rs)):
  the protocol messages — `Query`, `Hit`, `QueryResponse`, `Receipt`, `Challenge`,
  `ChallengeResponse`, `LeafOpening`, `CrawledDoc`, `Meter`, `SnapshotCommit`.
- **config** ([config.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/config.rs)):
  `Role`, `BootstrapPhase`, `NodeConfig`.

## 2. Transport: `argus-net`

The network sits behind a trait so nothing else depends on a concrete transport.

```rust
pub trait PeerNetwork {
    async fn dial(&self, multiaddr: &str) -> Result<NodeId>;
    async fn request(&self, peer: NodeId, request: &[u8]) -> Result<Vec<u8>>;
    async fn broadcast(&self, topic: &str, message: &[u8]) -> Result<()>;
    fn peers(&self) -> Vec<NodeId>;
}
```

- [`MockNetwork`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-net/src/lib.rs)
  is in-process and used by tests.
- The libp2p backend (QUIC + gossipsub + Kademlia) is behind the opt-in `libp2p` feature —
  **off by default** to keep the default build fast.
- [`PeerDirectory`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-net/src/discovery.rs)
  maps `ShardId → peers` so a query node knows whom to ask.

## 3. Storage: `argus-storage`

- [`CapacityGuard`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/capacity.rs)
  implements the hard rule: **refuse writes when full** and return
  `CapacityExceeded` — the "throw an error if there's not enough space" requirement.
- [`ContentStore`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/cas.rs)
  is a hash-verified content-addressed store: reads re-check the BLAKE3 hash on the way out.
- [`DiskStore`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/disk.rs)
  is the durable form of the same contract: a sharded blob tree with atomic, crash-safe
  writes and a manifest, so the store survives a restart (and rebuilds itself from the blob
  tree if the manifest is lost).
- [`erasure`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/erasure.rs)
  is a systematic **Reed–Solomon** code over GF(2⁸): `encode` splits a blob into
  `10 + 4` shards (any `10` rebuild it), `reconstruct` recovers from any `data_shards`
  survivors, and `place` spreads the shards across distinct hosters so no single loss
  costs more than one fragment.
- [`proofs`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs)
  implements `verify_retrieval`, `verify_storage_challenge`, `answer_storage_challenge`, and
  `replica_tag` — the enforcement core of the `Proof-of-*` family.
- [`post`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/post.rs)
  drives the per-epoch **PoSt sweep**: concurrent challenges over `PeerNetwork` with a
  deadline → verify openings against the shard root → `Meter::StorageProven` or a slashable
  `PostFault`.
- [`seal`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs)
  derives per-replica **PoRep** tags at store time (`tag_i = H(commitment ‖ replica ‖ hoster)`)
  and keeps the `tag → root` map; `detect_shared_tag` catches one physical copy claimed as
  several.
- [`por`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/por.rs)
  settles **PoR**: the consumer confirms a delivered retrieval (bytes match the promised
  hash) into a `Meter::RetrievalServed`, excluding self-dealing and catching replays.

## 4. Index: `argus-index`

- [`ShardMap`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-index/src/shard.rs):
  deterministic term→shard assignment.
- [`InvertedIndex`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-index/src/inverted.rs):
  postings with Merkle `postings_root` / `shard_root`.
- [`ForwardIndex`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-index/src/forward.rs):
  per-doc records + reverse link graph (edges point at **content hashes**).

## 5. Crawl: `argus-crawler`

[`Frontier`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-crawler/src/lib.rs)
(dedup + policy) plus
[`normalize_terms`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-crawler/src/normalize.rs)
(lowercase, stopwords, positions) feed crawler output into the index.

## 6. Query: `argus-query`

[`ResponseAggregator`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs)
fans out, applies **minimum agreement**, and **verifies** each included posting.
[`rank`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/rank.rs)
computes BM25 and a combined score **client-side** — hosters never set scores. See
[ranking.md](ranking.md).

## 7. Reputation: `argus-reputation`

[`reputation_score`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/score.rs)
(availability/retrieval/latency, faults decay multiplicatively) and
[`select_committee`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/select.rs)
(stake-weighted reservoir sampling — **not** top-N). See the white paper §9.

## 8. Consensus: `argus-consensus`

[`Committee`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs)
(2/3 quorum) and
[`SnapshotBuilder`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/snapshot.rs)
(fold shard roots into the epoch root). See [consensus.md](consensus.md).

## 9. Economics: `argus-econ`

[`Ledger`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/ledger.rs),
[`StakeTable`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs),
[`MeterBook`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs),
[`Obol`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/token.rs).
See [economics.md](economics.md).

## 10. Binaries

- [`argus-node`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-node/src/main.rs):
  the daemon. `build_config` merges CLI flags, env (`ARGUS_*`), and defaults; `demo_pipeline`
  exercises shard→directory→stake→committee to prove the crates compose.
- [`argus-api`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-api/src/main.rs):
  the agent-facing HTTP surface (`/health`, `/search`).
- [`argus-cli`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-cli/src/main.rs):
  operator tooling (`status`, `query`, `repute`, `stake`).

## 11. Lifecycle of a query (end-to-end)

1. **Normalize** the query (`argus-crawler`).
2. **Map** terms → shards (`ShardMap`).
3. **Resolve** shard → hosters (`PeerDirectory`).
4. **Select** a committee of `k` hosters (`argus-reputation::select_committee`).
5. **Scatter** `Query` messages (`argus-net`).
6. **Verify** each `Hit`'s Merkle inclusion against the shard root (`argus-query`).
7. **Re-rank** client-side (`rank.rs`).
8. **Return** a structured, provenance-rich response (`argus-api`).

Every step above is already represented by a tested primitive in this workspace; the
network loop that ties them together is the subject of
[plans/04-phase-query.md](../plans/04-phase-query.md).
