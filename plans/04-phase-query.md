# Phase 04 — Query

**Goal:** a query node normalizes a question, fans out to a committee of hosters, verifies
every hit's inclusion proof, re-ranks **client-side**, and returns a structured response
over HTTP — the surface AI agents consume.

**Status:** complete. The network loop is wired end-to-end over `MockNetwork` —
scatter → verify proofs → corroborate → re-rank — and observable at boot (see
`argus-node` `demo_query`). The content-anchored `Trust(d)` term is implemented
in the local engine (`argus-query` + `argus-api`), `argus-cli query` issues a
real HTTP request and prints the node's JSON, and the local engine memoizes
responses per `(query, limit, index root)`. The network scatter now fans out
every request concurrently with an opt-in early cutoff, so query latency is the
slowest reply rather than the committee sum.

## Deliverables

- Query lifecycle wired end-to-end over `MockNetwork`, then libp2p.
- `ResponseAggregator` with `min_agreement` + proof verification.
- Ranking: BM25 + content-anchored trust, computed client-side.
- `argus-api` `/search` returning real, proven hits.
- `argus-cli query` hitting the API for real.

## Tasks

- [x] `rank.rs` — `RankConfig`, `bm25`, `combined_score`.
- [x] `query/lib.rs` — `ScoredDoc`, `ResponseAggregator` (`aggregate`, `verify_response`,
      `min_agreement`), `scatter_set`.
- [x] `argus-api` `/health` + `/search` envelope (structured, provenance-rich).
- [x] **Scatter loop** (`argus-query/src/scatter.rs`): terms → shards →
      `PeerDirectory` → `select_committee` → `PeerNetwork::request` per shard,
      with timeouts and partial-result handling.
- [x] **Gather + verify:** deserialize `QueryResponse`, verify each `Hit`'s
      inclusion proof against `postings_root`; drop failures and record provable
      faults. Cross-hoster corroboration (`min_agreement`) absorbs relevance lies.
- [x] **Re-rank:** apply `combined_score`; expose per-hit `reported_by` (every
      surviving hit is proof-verified, so its proof status is implicit). Trust and
      site-quality are not yet carried on the wire, so the network path orders on
      text relevance alone.
- [x] **Trust term:** `Trust(d)` from the content-anchored link graph
      (`argus-query/src/trust.rs`: damped, min–max-normalized authority over
      `content_hash → content_hash` edges). The local engine (`argus-api`) builds
      the graph from indexed `<a href>` links and blends the term into the score.
- [x] **`argus-cli query`:** real HTTP call (`reqwest` against `{api}/search`) + JSON
      output — re-emits the node's response so agents get exactly what the API returned.
- [x] **Caching:** the local engine memoizes each ranked response per
      `(query, limit, index_root)`. The index root is a Merkle commitment over
      the whole index, so a re-index changes it and retires every stale entry
      automatically — no explicit flush. Hits/misses and the root surface on
      `/stats`.
- [x] **Latency budget:** the scatter loop dispatches every `(shard, hoster)`
      request concurrently (`FuturesUnordered`), so a query costs the slowest
      reply (bounded by `timeout`), not the committee sum. `QueryConfig::early_cutoff`
      stops collection once each non-empty shard has enough replies and drops the
      rest; `committee_size` is the tunable `k`. Timeouts on a silent hoster stay
      per-request faults. Tested by
      `scatter::tests::{slow_hosters_run_concurrently_not_serially, early_cutoff_stops_after_enough_replies}`.

## Definition of done

Against a 3-node `MockNetwork`, `GET /search?q=...` returns honest hits ranked
deterministically; a node that injects a fake hit is dropped and flagged; a node that
lies about relevance cannot change the order.

Demonstrated by `argus-query` tests (`scatter::tests::{honest_hits_verify_and_rank,
forged_hit_is_dropped_and_flagged, score_liar_cannot_change_order}`) and by
`argus-node`'s boot `demo_query` (verified hits logged, forged hit dropped with an
`invalid proof` fault).

## Risks

| Risk | Mitigation |
|---|---|
| Latency from wide scatter | parallel fan-out, committee cap, early cutoff |
| Partial failures | min-agreement + partial-result envelope, never block on one hoster |
| Trust term coupling | keep `Trust(d)` a pure function of committed graph data |
| API shape churn | version the API; agents pin `protocol_version` |
