# Phase 03 — Index & Crawl

**Goal:** content that enters the corpus is signed (PoC), indexed into the term-sharded
inverted index, and committed by Merkle root so any posting can be proven.

**Status:** primitives present; crawl→index pipeline not wired end-to-end.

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
- [ ] **PoC pipeline:** `CrawledDoc` (signed) → canonicalize → hash → dedup → index.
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
