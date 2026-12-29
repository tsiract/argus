# Visual Map

A picture-first companion to the prose docs. Every diagram below is [Mermaid](https://mermaid.js.org)
and renders directly on GitHub. Where a diagram and a doc disagree, the doc (and the code) win —
these are maps, not the territory.

| To learn… | Read |
|---|---|
| what the crates are and how they depend | [§1 Crate map](#1-crate-map--how-argus--compose) |
| what "the network" actually is today | [§2 The transport seam](#2-the-transport-seam--what-the-network-is-today) |
| how two peers connect | [§3 Connection](#3-how-a-connection-works) · [§4 Discovery](#4-how-discovery-works) |
| how a search works and how `MockNetwork` proves it | [§5 Query lifecycle](#5-the-query-lifecycle--how-mocknetwork-proves-it) |
| how a byte is proven through its life | [§6 Proof-of-*](#6-the-proof-of--life-of-a-byte) |
| how OBOL is earned | [§7 Earning OBOL](#7-how-to-earn-obol) |
| how one epoch settles | [§8 The epoch](#8-one-epoch-end-to-end) |
| how the network grows up | [§9 Bootstrap phases](#9-bootstrap-phases) |
| what is shipped vs. designed | [§10 Status](#10-shipped-vs-designed) |

---

## 1. Crate map — how `argus-*` compose

`argus-core` is the spine; every arrow points "depends on". The three binaries sit on top and
wire the libraries into a daemon, an API, and a CLI.

```mermaid
flowchart TD
    core["argus-core<br/>ids · crypto BLAKE3 · merkle · wire · time · config"]

    net["argus-net<br/>PeerNetwork trait · handshake · genesis · discovery"]
    storage["argus-storage<br/>CAS · erasure · capacity · Proof-of-* verifiers"]
    index["argus-index<br/>shard map · inverted · forward · links"]
    crawler["argus-crawler<br/>frontier · normalize · PoC"]
    reputation["argus-reputation<br/>score · stake-weighted select"]
    econ["argus-econ<br/>ledger · stake · meter · token"]
    query["argus-query<br/>scatter-gather · verify · rank"]
    consensus["argus-consensus<br/>committee · snapshot · epoch loop"]

    net --> core
    index --> core
    index --> net
    storage --> core
    storage --> net
    crawler --> core
    crawler --> index
    reputation --> core
    econ --> core
    query --> core
    query --> index
    query --> net
    query --> reputation
    consensus --> core
    consensus --> econ
    consensus --> index
    consensus --> reputation
    consensus --> query

    daemon["argus-node — daemon, runs roles"]
    api["argus-api — HTTP search API + UI"]
    cli["argus-cli — the argus operator binary"]

    daemon --> consensus
    daemon --> storage
    daemon --> query
    daemon --> reputation
    api --> crawler
    api --> query
    cli --> econ
    cli --> index
```

The four **roles** a node can run (`NodeConfig.roles`):

| Role | Does | Earns via |
|---|---|---|
| `Hoster` | stores shards + blobs, answers retrievals, obeys PoSt | PoSt / PoR |
| `Query` | serves the HTTP API to agents and users | consumer fees |
| `Crawler` | fetches pages, submits signed `CrawledDoc`s | PoC |
| `Validator` | co-signs `SnapshotCommit`s, slashes faults | epoch reward + fees |

---

## 2. The transport seam — what "the network" is today

Everything talks to the network through **one trait**, so the wire can be swapped without
touching the protocol logic:

```mermaid
flowchart LR
    q["argus-query::QueryRunner"]
    p["argus-storage::PostLoop"]

    trait["trait PeerNetwork<br/>dial · request · broadcast · peers"]

    mock["MockNetwork — test-only<br/>in-process, no sockets<br/>used by tests + the `testing` demo"]
    real["Libp2pNetwork — SHIPPED<br/>QUIC + gossipsub + identify<br/>behind the `libp2p` feature"]

    q --> trait
    p --> trait
    trait --> mock
    trait -. "feature = libp2p" .-> real
```

**Read this before believing anything is broken.** The *protocol* (scatter-gather, proofs,
settlement, committee) is fully real and tested. The **wire** is real too: `Libp2pNetwork`
(behind the `libp2p` feature) carries the exact same `Query` / `QueryResponse` / `Challenge` /
`CrawledDoc` / `SnapshotCommit` bytes over QUIC, and `MockNetwork` — a test-only, in-process
`PeerNetwork` — delivers those same bytes for tests, so the whole multi-node flow runs
without sockets. The transport replaces *how bytes move*, not *what they mean*.

---

## 3. How a connection works

The preamble is a signed, network-gated, anti-replay handshake — a BitTorrent-style preamble
with a real crypto identity. This module is **dependency-free and tested today**; the transport
just carries its bytes.

```mermaid
sequenceDiagram
    participant D as Dialer — new node
    participant S as Listener — seed or peer

    D->>S: dial multiaddr /ip4/.../udp/4001/quic-v1
    Note over D,S: transport opens the QUIC connection
    D->>S: Handshake { network_id, public_key, nonce, transport_binding, signature }
    S->>S: check HANDSHAKE_MAGIC == "argus/1"
    S->>S: reject if network_id != my network
    S->>S: verify signature over digest of network_id ‖ public_key ‖ nonce ‖ binding
    S->>S: reject if nonce replayed or binding != this connection
    S-->>D: Handshake, reverse direction
    D->>D: same checks
    Note over D,S: both verified — node_id = BLAKE3 public_key is trusted, payload may flow
```

Why each field exists ([handshake.rs](../crates/argus-net/src/handshake.rs)):

| Field | Guards against |
|---|---|
| `HANDSHAKE_MAGIC` + `network_id` | talking to a foreign network (mainnet vs testnet) |
| `public_key` → `node_id` | spoofed identity: identity is the *hash of a key*, not a name |
| `nonce` | replaying a captured handshake onto a new session |
| `transport_binding` | replaying a handshake onto a *different* connection |
| `signature` | forging the key you claim |

---

## 4. How discovery works

Three layers, in order of fallback — the crypto pattern verbatim. Seeds are a bootstrap
*convenience*; the DHT is what keeps the network alive once you can reach one peer.

```mermaid
flowchart TD
    cold["cold start — 0 peers"] --> seeds["1 · hardcoded seed multiaddrs (baked into genesis)"]
    seeds --> dns["2 · DNS seeds (rotatable without a release)"]
    dns --> kad["3 · Kademlia DHT (self-sustaining)"]
    kad --> prov["provider records — ShardId → peers<br/>'who holds shard 42?'"]
    kad --> gossip["gossipsub — peer announcements"]
    seeds -. "reach ONE live peer" .-> kad
```

> The three layers now ship behind the `libp2p` feature: hardcoded and DNS seeds are dialed at
> boot ([`seeds::dial_targets`](../crates/argus-net/src/seeds.rs)), and the Kademlia DHT publishes
> and resolves `ShardId → peers` provider records. The daemon answers `CrawledDoc` / `Query` /
> `Challenge` requests over the wire (§10, item iii).

---

## 5. The query lifecycle — and how `MockNetwork` proves it

A query never trusts a hoster. The client fans out, **verifies every hit against a Merkle
root**, corroborates across hosters, then re-ranks locally. `MockNetwork` is what lets the
whole of this run and be *proven* in tests and at daemon boot, with no sockets.

```mermaid
sequenceDiagram
    participant C as Client — QueryRunner
    participant Dir as PeerDirectory
    participant Rep as argus-reputation
    participant Net as MockNetwork
    participant H as committee hosters

    C->>Dir: normalize terms, map to shards, resolve hosters
    C->>Rep: select k hosters, stake-weighted
    C->>Net: broadcast Query for each shard
    Net->>H: deliver in-process
    H-->>Net: QueryResponse { hits, postings_root, proofs, snapshot, receipt }
    Net-->>C: collect responses
    Note over C: verify each hit — posting_leaf(hit) vs postings_root

    alt proof fails — forged response
        C->>C: drop it, record Fault { responder }
    else proofs verify
        C->>C: corroborate by (doc, score, content hash)
        Note over C: a lied-about score is out-voted by honest hosters
        C->>C: drop any doc below min_agreement
    end

    C->>C: re-rank client-side — BM25 + Trust(d) + site quality
    C-->>C: ranked, provenance-rich results — never a hoster's own score
```

This is *proven*, not asserted, by the test suite in
[scatter.rs](../crates/argus-query/src/scatter.rs) and the boot-time demo in
[argus-node](../crates/argus-node/src/main.rs):

| Test / demo | Proves |
|---|---|
| `honest_hits_verify_and_rank` | the happy path verifies and ranks |
| `forged_hit_is_dropped_and_flagged` | a fabricated hit fails Merkle verification and becomes a slashable `Fault` |
| `score_liar_cannot_change_order` | a false score is out-voted; the honest order holds |
| `slow_hosters_run_concurrently_not_serially` | scatter fans out concurrently, not serially |
| `early_cutoff_stops_after_enough_replies` | an optional cutoff can stop early |
| `argus-node demo_query` (a `--features testing` build) | the same flow, including a forged responder, runs at daemon boot |

`DelayNetwork` in the tests is a *third* `PeerNetwork` implementation — proof that the trait
seam really is transport-agnostic, not just `MockNetwork`-shaped.

---

## 6. The `Proof-of-*` life of a byte

Four protocols cover the whole life of a byte: *how it entered*, *how many copies*, *that it
persists*, and *that it was served*. Every failure is a deterministic, slashable fault.

```mermaid
flowchart LR
    crawl["crawl"] -->|"PoC · signed fetch"| store["store"]
    store -->|"PoRep · per-copy tag"| persist["persist"]
    persist -->|"PoSt · random challenge each epoch"| serve["serve"]
    serve -->|"PoR · receipt + settle"| paid["paid"]

    crawl -. "re-fetch disagrees" .-> slash["SLASH — seize stake"]
    store -. "two replicas share a tag" .-> slash
    persist -. "challenge fails or times out" .-> slash
    serve -. "receipt fails hash-check" .-> slash
```

---

## 7. How to earn OBOL

OBOL is minted **only against verified physical work** — never a hash race. Each kind of work
becomes a `Meter`, meters settle into `Payout`s, and settlement mints emission bounded by the
supply cap.

```mermaid
flowchart TD
    hoster["Hoster — PoSt passed"] --> ms["Meter::StorageProven { shard, bytes }"]
    server["Server — PoR receipt verified"] --> mr["Meter::RetrievalServed(receipt)"]
    crawler["Crawler — PoC accepted"] --> mc["Meter::CrawlAccepted { doc }"]

    ms --> book["MeterBook::record(node, meter, Rates)"]
    mr --> book
    mc --> book

    book -. "self-dealing — responder is also the requester" .-> drop["earns nothing"]
    book --> settle["MeterBook::settle → Obol owed per node"]

    settle --> loop["EpochLoop::settle(faults)"]
    loop --> s1["1 · slash every provable fault — seize whole stake"]
    loop --> s2["2 · mint epoch_emission — cap-bounded, identity order"]
    s2 --> ledger["Ledger — balances in µOBOL"]

    validator["Validator — co-signs the epoch"] --> reward["epoch reward + fees"]
```

Rules that make the money honest:

- **Proof ⇒ penalty.** Every earning action is paired with a slash condition (a failed PoSt,
  a bad PoR receipt, a PoC contradiction, an invalid index root).
- **Self-dealing is dropped.** A node paying itself mints nothing, so emission tracks *external*
  demand, not a closed loop.
- **Capped emission.** `epoch_emission` never pushes `Σ balances` past `TOTAL_SUPPLY_MICRO`
  (1,000,000,000 OBOL). Genesis pays a flat subsidy, Growth halves, Mature decays as an
  asymptotic tail.

Rates live in [`Rates`](../crates/argus-econ/src/meter.rs) (`storage_per_byte = 1`,
`retrieval_per_unit = 10`, `crawl_per_doc = 100` µOBOL) so they are tunable without touching
the accounting.

---

## 8. One epoch, end to end

An epoch is a fixed window (proposed 600 s). During it, work accrues; at the close, validators
settle it and co-sign **one object**: a `SnapshotCommit`.

```mermaid
sequenceDiagram
    participant H as Hosters
    participant Cr as Crawlers
    participant V as Validators
    participant EL as EpochLoop
    participant SC as SnapshotCommit

    Note over H,V: during the epoch
    V->>H: PoSt Challenge — random leaf offsets
    H-->>V: ChallengeResponse, or timeout → fault
    Cr->>EL: CrawledDoc — PoC-signed, accepted
    H->>EL: Meter::StorageProven / RetrievalServed
    Cr->>EL: Meter::CrawlAccepted

    Note over EL: epoch close
    EL->>EL: 1 · slash provable faults
    EL->>EL: 2 · MeterBook::settle → owed per node
    EL->>EL: 3 · mint emission, bounded by the supply cap
    EL->>SC: fold index_root + stake_root + settlement_root
    V->>SC: co-sign, ≥ ⅔ committee stake
    SC-->>V: final once quorum is reached
```

The commit binds three roots ([consensus.md](consensus.md)):

```mermaid
flowchart TD
    shards["every shard's postings_root"] --> ir["index_root"]
    st["StakeTable"] --> sr["stake_root"]
    settle["net payouts + slashes"] --> setr["settlement_root"]
    ir --> sc["SnapshotCommit { epoch, index_root, stake_root, settlement_root, signatures ≥ ⅔ }"]
    sr --> sc
    setr --> sc
    sc --> digest["digest = epoch ‖ index_root ‖ stake_root ‖ settlement_root"]
    digest --> seed["next epoch's committee seed — unpredictable now, verifiable later"]
```

---

## 9. Bootstrap phases

A 15-member trustless committee cannot exist on day one, so the protocol runs in explicit,
incentive-shaped phases. `k` only grows, so soundness never regresses.

```mermaid
stateDiagram-v2
    [*] --> Genesis
    Genesis --> Growth: ≥ 7 independent staked peers + stake + stable epochs
    Growth --> Mature: ≥ 15 independent staked peers + stake + stable epochs
    Mature --> [*]

    note right of Genesis
        k = 3, quorum ⅔ (2 sigs)
        seed validators privileged
        heavy subsidy
    end note
    note right of Growth
        k = 7, quorum ⅔
        quorum ramping
        tapering emission
    end note
    note right of Mature
        k = 15, quorum ⅔
        fully trustless
        asymptotic tail, fees dominate
    end note
```

---

## 10. Shipped vs. designed

```mermaid
flowchart LR
    subgraph shipped["SHIPPED and tested — real"]
        s1["protocol logic<br/>scatter-gather · proofs · settlement"]
        s2["identity + handshake<br/>Ed25519 · network gate · anti-replay"]
        s3["storage · index · econ · consensus"]
        s4["Libp2pNetwork wire<br/>QUIC + gossipsub + identify"]
        s5["argus-api<br/>self-hosted personal engine"]
        s6["discovery<br/>DNS seeds + Kademlia DHT"]
        s7["validator loop in argus-node<br/>validate · settle"]
    end
    subgraph designed["DESIGNED — not wired yet"]
        s8["node request handlers<br/>CrawledDoc · Query · Challenge"]
    end
```

The honest one-liner: **the network protocol is done, and the wire now ships** — `Libp2pNetwork`
is real (QUIC) and the daemon constructs it at boot, with live discovery (DNS seeds + Kademlia
DHT) alongside it, and the daemon's `validator` role runs the live epoch loop (PoSt sweep →
settle), and the daemon answers per-request `CrawledDoc` / `Query` / `Challenge` requests over
the wire. The placement the loop polices is not yet fed from those handlers — see the status notes in
[plans/00-roadmap.md](../plans/00-roadmap.md) and the transport seam in
[architecture.md §2](architecture.md).

## See also

- [architecture.md](architecture.md) — the prose version of §1 with per-module detail
- [economics.md](economics.md) — the prose version of §7
- [consensus.md](consensus.md) — the prose version of §8
- [bootstrap/cold-start.md](bootstrap/cold-start.md) · [bootstrap/joining-and-sync.md](bootstrap/joining-and-sync.md) — §4 and §9
- [protocols/](protocols/README.md) — the prose version of §6
