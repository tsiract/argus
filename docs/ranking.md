# Ranking & Anti-Manipulation

Ranking is where a search engine is easiest to corrupt and hardest to prove correct. Argus
makes two moves:

1. **The consumer ranks.** A hoster never sends a score. It sends *features* and *proofs*.
   The consumer (or its query node) recomputes the order locally.
2. **Trust is anchored in content, not URLs.** The link graph used for authority is built
   over **content hashes**, which cost real storage to fabricate.

## 1. Scatter-gather

[`argus-query`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs):

```
query ──normalize──▶ terms ──ShardMap──▶ shards ──PeerDirectory──▶ hosters
        │
        └─ select_committee (k hosters per shard)
                 │
   scatter ──────┼────────────▶ Query{term, shard, epoch}
                 │
   gather  ◀─────┘  QueryResponse{ hits[], proofs[] }
                 │
                 ├─ verify each Hit's Merkle inclusion vs shard_root
                 ├─ require ≥ min_agreement independent hosters
                 └─ re-rank locally
```

[`ResponseAggregator`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs)
enforces `min_agreement`: a hit no one corroborates is dropped, which kills the cheapest
attack (a single lying hoster injecting a result).

## 2. Verification

Every `Hit` carries a Merkle proof that its posting exists under the shard's committed
root. [`verify_response`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs)
checks it with the shared
[`verify_inclusion`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/merkle.rs).
A hit whose proof fails is discarded **and** is evidence of a **provable fault** against
the claiming hoster.

## 3. Scoring

[`rank.rs`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/rank.rs):

```
score(d, q) = w_bm25 · BM25(d, q) + w_trust · Trust(d) + w_quality · Quality(d)
```

- **BM25** is a pure function of the (proven) term frequencies and document lengths. Same
  inputs → same output, verifiable by anyone.
- **Trust(d)** comes from the content-anchored link graph (§5).
- **Quality(d)** is the site-optimization score (§4).

Because all three terms are recomputed from proven inputs, a malicious hoster's *reported*
order is irrelevant.

## 4. Site optimization ("how ranking of sites works")

Relevance alone rewards thin or broken pages that merely repeat the query. Argus adds a
second, fully inspectable axis: **how well-engineered a page is**. The score lives in
[`site.rs`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/site.rs)
and has two halves:

```
Quality(page) = hygiene(page) × (1 − demotion(page))
```

- **Hygiene** is a weighted mean of fifteen signals, each in `[0, 1]`: title and
  description length (banded — too short *and* too long are penalized), canonical
  (self-referential scores highest), responsive viewport, `lang`, charset, JSON-LD
  structured data, Open Graph, Twitter cards, `hreflang` alternates, an advertised feed,
  HTTPS, headings, content depth, and outbound links. Weights are relative, so only ratios
  matter.
- **Demotion** is a multiplicative penalty for keyword stuffing, driven by the ratio of the
  most frequent term to total tokens. It pushes spam down without letting any single signal
  dominate.

Every input is a Google-signature signal re-derivable from the page bytes, so two clients
given the same page compute the same score — the same guarantee BM25 enjoys.

**Site-level aggregate.** A single lucky landing page shouldn't carry a whole domain. Each
site (`scheme://host`) keeps a mean quality across every page Argus has indexed, and a
page's *effective* quality blends the two:

```
effective_quality(page) = 0.65 · page_quality + 0.35 · site_mean
```

**Auditable by construction.** `score` returns the total plus a per-signal breakdown, so
the query API and the local UI can show exactly why a result moved up or down (the UI
renders a "ranking" disclosure on every result).

**Attack note.** Classic SEO buys on-page wins (better titles, structured data, HTTPS) —
which Argus *intentionally rewards*, because those are real engineering quality. The
manipulable signals are the cheap ones: stuffing is demoted, and the site-level mean means
a page cannot be propped up by padding a single URL. On the network the quality term is
computed by the **consumer**, never reported by the hoster, so it cannot be sold as an ad
slot.

## 5. Why a content-anchored graph resists link farms

Classic PageRank gaming: build ten thousand pages that link to each other, inflating
authority for free. Argus changes the cost structure:

- An edge is `content_hash → content_hash`. To add an edge, the farmer must **host the
  target's actual bytes** — which are content-addressed and cannot be swapped out.
- Hosted bytes must be **PoSt-proven every epoch**, so each fabricated edge carries a
  **recurring, slashable** cost, not a one-time cost.
- Edges are part of a **snapshot-committed** object: adding edges later is a fork, not a
  silent edit.
- Trust contributions are damped by hoster **stake weight** and **reputation**, so a cheap
  Sybil farm cannot outweigh an honest, staked cluster.

**The function.** Trust is computed by the [`trust`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/trust.rs)
module as a damped authority iteration over the committed graph — a pure function of its edges:

```
T(x)      = (1 − d) + d · Σ_{s → x} T(s) / outdeg(s)     (damping d = 0.85)
trust(x)  = (T(x) − min T) / (max T − min T)             (min–max normalized to [0, 1])
```

Two consequences fall out of the shape: a page nobody links to has **no** authority (`0`, not a
free baseline), and a mutual-link cycle (`A ↔ B`) propagates no *net* authority — the cheapest
two-page farm cancels to zero. The local engine applies this base score directly; on the network
it is further damped by each hoster's stake weight and reputation (§6).

Net effect: buying rank costs *ongoing real storage*, and the network can *prove* the rank
was computed from committed data.

## 6. Sybil resistance for ranking

A rank-boosting Sybil must:

1. pay the identity **proof-of-work ticket**,
2. **stake** OBOL to be eligible to answer,
3. **store** real content for every edge it wants to count,
4. keep **passing PoSt** every epoch, or be slashed.

Steps 3–4 make Sybil ranking an *operating expense that never stops*. This is the intended
difference from web2 SEO, where the marginal cost of a fake link approaches zero.

## 7. Attack → mitigation summary

| Attack | Mitigation |
|---|---|
| Single hoster injects a fake hit | Merkle proof fails → drop + provable fault |
| Hoster lies about relevance | hoster can't set score; consumer recomputes |
| Link farm | content-anchored edges + recurring PoSt cost |
| Cheap Sybil | PoW ticket + stake + storage to have influence |
| Bribing "the top 15" | committee selected by *sampling*, unpredictable pre-seed |
| Retroactive graph edit | snapshot commit → detected fork |
| Spam content | recurring storage/epoch cost makes spam non-scaling |
| Keyword stuffing | quality demotion scales with dominant-term ratio |
| Buying "on-page SEO" | quality is consumer-computed, not hoster-reported; site-mean blocks single-page padding |
