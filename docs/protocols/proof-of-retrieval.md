# Proof-of-Retrieval (PoR)

**Question:** *Did you actually serve the bytes you charged for?*

PoR closes the payment loop. Storage (PoSt) proves data *persists*; PoR proves data was
*delivered* and therefore *earned*.

## 1. The receipt

When a hoster serves a document, it issues a receipt:

```
Receipt {
    query_id:     Hash,
    doc_id:       DocId,
    content_hash: Hash,        // BLAKE3 of the served bytes
    bytes:        u64,         // number of bytes served
    served_at:    Timestamp,
    hoster:       NodeId,
    signature:    Signature,
}
```

Verified by [`verify_retrieval`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs).

## 2. Flow

```
consumer ──Query──▶ hoster
consumer ◀─Hits─── hoster            (each Hit has a Merkle proof of its posting)
consumer ──Fetch──▶ hoster           (request the actual bytes)
consumer ◀─bytes + Receipt─ hoster
consumer: check BLAKE3(bytes) == content_hash
consumer: confirm receipt
            │
            ▼
        settlement: credit hoster, debit consumer
```

The consumer's **confirmation** is the trigger: it has the bytes and the hash, so it can
check delivery locally with one equation. The confirmation path lives in
[`por`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/por.rs)
([`RetrievalBook::confirm`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/por.rs)):
it verifies the bytes, rejects byte-inflation, drops self-dealing, catches replays, and
settles the rest into a `Meter::RetrievalServed`.

## 3. Why the consumer must confirm

If hosters could self-issue valid receipts, they could bill the network for retrievals that
never happened. Requiring the *consumer's* confirmation ties payment to actual delivery.
This is also where **self-dealing is excluded**: if `consumer_id == hoster_id`, the payout
is dropped ([economics.md](../economics.md) §5).

## 4. Reward & slashing

- **Reward:** a settled `Meter::RetrievalServed` event credits the hoster the retrieval fee
  (the consumer's [`RetrievalBook`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/por.rs)
  emits it; [`MeterBook::record`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs)
  converts it to a payout).
- **Slash:** a receipt whose bytes fail the hash-check on the consumer side is a **provable
  fault** → slash. Double-issuing receipts for the same `query_id` is likewise a fault.

## 5. Interaction with the query path

PoR is the last mile of the query lifecycle in
[architecture.md](../architecture.md#11-lifecycle-of-a-query-end-to-end):

- scatter-gather returns **Hits with inclusion proofs** (free, cheap),
- only when the consumer wants the *bytes* does PoR engage and money move.

This keeps search latency independent of payment: browsing results is free; taking delivery
is metered.

## 6. Anti-abuse notes

- **Receipt replay:** receipts are bound to `query_id` and `served_at`; a nonce per query
  prevents reuse.
- **Byte-inflation:** `bytes` is checked against `BLAKE3` length; claiming more bytes than
  served fails verification.
- **Selective denial:** a hoster that answers Hits but never serves bytes loses the
  retrieval fee and accrues PoSt/quorum pressure, degrading its standing.

## 7. Open questions

- Async settlement windows and dispute resolution deadlines (backlog).
- Whether to batch many receipts per epoch vs. settle per retrieval.
- Privacy of `query_id` (linkability) — see backlog.
