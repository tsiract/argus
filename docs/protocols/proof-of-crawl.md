# Proof-of-Crawl (PoC)

**Question:** *Did a crawler really fetch this document, and is it unmodified?*

PoC is the gate through which content enters the corpus. Without it, a peer can fabricate
pages or silently alter them to poison the index.

## 1. Statement

A crawler that fetched a page publishes a signed record:

```
CrawledDoc {
    doc_id:       DocId,          // UUIDv7
    url:          String,
    content_hash: Hash,           // BLAKE3(canonical_bytes)
    fetched_at:   Timestamp,
    crawler_id:   NodeId,
    signature:    Signature,      // over the fields above
}
```

Canonicalization (strip volatile bits: session ids, timestamps in markup, ad slots) is part
of the crawled document's *definition*: two honest crawlers fetching the same static page
must arrive at the same `content_hash`. The canonical form is versioned with
`PROTOCOL_VERSION` so the rule is unambiguous.

## 2. Verification

1. **Signature** — anyone can check `signature` against `crawler_id`.
2. **Re-fetch** — any peer may re-fetch `url` and compare `content_hash`.
   - static pages: **exact** match expected.
   - dynamic pages: match within a **tolerance window** (declared per-URL by cache headers);
     a mismatch outside the window is a **provable fault**.
3. **Agreement** — multiple independent crawlers reporting the same hash for the same URL
   in the same epoch raises confidence; a *contradiction* between two well-reputed
   crawlers is a fault for whichever side fails re-fetch.

## 3. Rewards & slashing

- **Reward:** crawl subsidy on acceptance (a `Meter::CrawlAccepted` event).
- **Slash:** a PoC contradiction that survives re-fetch slashes the dishonest crawler's
  stake ([`StakeTable::slash`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs)).

## 4. Why it matters

- Fabricated content dies at re-fetch.
- Selective alteration (a "censored" copy) is detectable because the hash won't match.
- The `content_hash` becomes the doc's **identity**, so downstream logic (index, links,
  retrieval) is all anchored to bytes, not to a URL someone can redefine.

## 5. Limits & open questions

- Genuinely dynamic pages (login walls, A/B tests, geolocation) need a canonical-and-
  tolerate strategy; the tolerance window is a governance parameter.
- A crawler could re-fetch *once* and then claim freshness later; freshness claims are
  covered by the crawl reward only within a recency bound (backlog:
  [plans/07-backlog.md](../../plans/07-backlog.md)).
