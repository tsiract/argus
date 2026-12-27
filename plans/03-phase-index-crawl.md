# Phase 03 — Index & Crawl

**Goal:** content that enters the corpus is signed (PoC), indexed into the term-sharded
inverted index, and committed by Merkle root so any posting can be proven.

**Status:** complete. Content that enters the corpus is signed (PoC), indexed into the
term-sharded inverted index, placed on custodians, and committed by Merkle root each epoch.
The PoC pipeline (canonicalize → hash → sign → dedup → index), shard placement, snapshot
roots, tombstones, link-graph commit, and incremental updates are all wired and tested.

## Deliverables

- Deterministic term→shard mapping (`ShardMap`).
- Inverted index with Merkle `postings_root` / `shard_root`.
- Forward index + content-anchored reverse link graph.
- Crawler frontier (dedup, policy) + normalization feeding the index.
- PoC signing/verification for crawled docs.

## Tasks

- [x] `shard.rs` — `ShardId::of_term`, `shards_for` (deterministic).
- [x] `inverted.rs` — `Posting`, `InvertedIndex` with Merkle roots.
- [x] `forward.rs` — `DocRecord`, `ForwardIndex` + reverse link graph.
- [x] `crawler/lib.rs` — `CrawlPolicy`, `Frontier` dedup.
- [x] `normalize.rs` — `normalize_terms` (lowercase, stopwords, positions).
- [x] **PoC pipeline:** `CrawledDoc` (signed) → canonicalize → hash → dedup → index
      (`argus-crawler/src/poc.rs`): versioned canonical form, content hash, crawler signing,
      and `Indexer::admit` (verify signature → dedup by content hash → store postings +
      forward record). PoC re-fetch and multi-crawler agreement (spec §2.2–2.3) remain, as
      does the concrete Ed25519 key type behind the `Signer` seam.
- [x] **Sharding placement:** assign shards to hosters via `PeerDirectory`
      (`argus-index/src/placement.rs`): rendezvous (highest-random-weight) hashing picks
      distinct custodians per shard, stable under churn; persists to JSON and installs into
      a `PeerDirectory` so the query path sees the same assignment.
- [x] **Snapshot roots:** roll shard roots into `SnapshotBuilder` each epoch
      (`SnapshotBuilder::absorb(&EpochIndex)` folds every per-shard root into the snapshot
      root; `argus-consensus` depends on `argus-index`).
- [x] **Tombstones:** document deletions/expiry with provable removal semantics
      (`argus-index/src/tombstone.rs`): a content hash is buried at an epoch, committed by a
      Merkle root, and provable; re-crawling identical bytes cannot resurrect it.
- [x] **Link graph commit:** edges as `content_hash → content_hash`, committed per epoch
      (`argus-index/src/links.rs`): `LinkGraph::from_forward`, per-epoch `root()`, and the
      `reverse_adjacency` the trust rank walks.
- [x] Incremental updates within an epoch (batch at close vs. continuous)
      (`argus-index/src/update.rs`): `EpochIndex` keeps postings, forward records, and
      tombstones in step; `UpdateMode::{Continuous, BatchAtClose}`.

## Definition of done

Given a set of fetched pages, Argus produces a sharded index whose roots are committed, and
for any `(term, doc)` pair a `verify_inclusion` proof succeeds against the shard root.

## Risks

| Risk | Mitigation |
|---|---|
| Canonicalization ambiguity | version the canonical form with `PROTOCOL_VERSION` |
| Shard skew (hot terms) | monitor distribution; allow shard splitting later |
| Link-graph storage blowup | cap edges/doc; prune by trust below threshold |
| Deletion semantics | define tombstones now, not after launch |
