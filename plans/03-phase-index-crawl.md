# Phase 03 — Index & Crawl

**Goal:** content that enters the corpus is signed (PoC), indexed into the term-sharded
inverted index, and committed by Merkle root so any posting can be proven.

**Status:** primitives present; the PoC pipeline (canonicalize → hash → sign → dedup →
index) is wired and tested. Sharding placement, snapshot roots, tombstones, link-graph
commit, and incremental updates remain.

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
- [ ] **Sharding placement:** assign shards to hosters via `PeerDirectory`; persist.
- [ ] **Snapshot roots:** roll shard roots into `SnapshotBuilder` each epoch.
- [ ] **Tombstones:** document deletions/expiry with provable removal semantics.
- [ ] **Link graph commit:** edges as `content_hash → content_hash`, committed per epoch.
- [ ] Incremental updates within an epoch (batch at close vs. continuous).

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
