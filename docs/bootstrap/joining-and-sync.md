# Joining the Network & Staying in Sync

> How a stranger finds Argus, downloads what it needs, and keeps up — without ever holding
> the whole index.

Every P2P network answers the same three questions, and Argus answers them the way Bitcoin
and Ethereum do, adapted for **sharded** state rather than a single chain:

1. **What network is this?** → genesis identity
2. **Who else is out there?** → discovery
3. **What is true right now?** → sync

```
   genesis (baked in)        discovery              sync (per epoch)
 ┌──────────────────┐   ┌──────────────────┐   ┌────────────────────────┐
 │ epoch-0 root +    │──▶│ seeds → DNS →    │──▶│ SnapshotCommit (gossip) │
 │ seed multiaddrs   │   │ Kademlia DHT     │   │ → shard diff → verify   │
 └──────────────────┘   └──────────────────┘   └────────────────────────┘
```

---

## 1. Network identity — "what network is this?"

Argus has a genesis, exactly like a chain has a genesis block.

- The **epoch-0 `SnapshotCommit`** (`index_root`, `stake_root`, `settlement_root`) is
  published and its **hash is the network ID**.
- That hash (and a small set of **seed multiaddrs**) is compiled into the client — the
  equivalent of Bitcoin's hardcoded bootnodes and Ethereum's `bootnodes`.
- Two nodes on different networks (different genesis hashes) will never talk: the handshake
  rejects a mismatched network ID. This prevents testnet/mainnet cross-contamination.

Relevant config already exists in
[`NodeConfig`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/config.rs):

```toml
listen = ["/ip4/0.0.0.0/udp/4001/quic-v1"]   # where I accept peers
seeds  = ["/dns4/seed1.argus.network/udp/4001/quic-v1", ...]  # where I dial first
```

## 2. Discovery — "who else is out there?"

Three layers, in order of fallback. This is the crypto pattern verbatim.

### 2.1 Seed nodes (hardcoded)

The shipped client dials its baked-in **seed** peers first. Simple, but a shipped list goes
stale — hence layer 2.

### 2.2 DNS seeds

A **DNS seed** is a domain that returns multiaddrs of currently-healthy peers (Bitcoin's
`seed.bitcoin.sipa.be`, Ethereum's DNS discovery). It lets the operator set rotate without
a client release:

```
$ dig +short seed1.argus.network
/ip4/203.0.113.7/udp/4001/quic-v1/p2p/12D3Koo...
```

### 2.3 Kademlia DHT (self-sustaining)

Once a node reaches **one** seed, discovery becomes trustless:

- Join the **Kademlia DHT** (`libp2p::kad`); learn the neighborhood.
- Store **provider records**: `ShardId → [peers]`. "Who holds shard 42?" becomes a DHT
  lookup, so query nodes can always find holders of any shard.
- Announce new peers **gossipsub**-style on the discovery topic.

The seed list is a **bootstrap convenience**, not a dependency. If every seed died, nodes
already in the DHT would keep the network alive.

> Transport is behind the [`PeerNetwork`](../../crates/argus-net/src/lib.rs) trait, so the
> DHT/gossipsub specifics live only in the (opt-in) `libp2p` backend. See
> [`plans/06-phase-reputation-bootstrap.md`](../../plans/06-phase-reputation-bootstrap.md).

### 2.4 The signed handshake (BitTorrent-style)

Once a peer's address is known, Argus connects the way BitTorrent does — dial,
exchange a preamble, verify you are in the *same* set, then talk — but with a
crypto identity that closes BT's two gaps (spoofable `peer_id`, unauthenticated
messages). The preamble is [`Handshake`](../../crates/argus-net/src/handshake.rs),
a signature-verified adaptation of BT's 68-byte wire handshake:

| BitTorrent | Argus | Note |
|---|---|---|
| `pstr` (`"BitTorrent protocol"`) | `HANDSHAKE_MAGIC` (`"argus/1"`) | protocol tag, versioned with `PROTOCOL_VERSION` |
| `info_hash` (the swarm) | `network_id` | same network or drop — the gate |
| `peer_id` (self-declared) | `public_key` → `node_id` | identity is the **hash of a key**, not a name |
| reserved bits | `transport_binding` | binds the identity to **this** connection |

The peer signs a digest binding `network_id ‖ public_key ‖ nonce ‖ transport_binding`;
a verifier recovers the key, checks the network, checks the connection binding, and
verifies the signature — all **before any payload is trusted**. Replay onto another
connection fails (the binding differs), a foreign network is rejected up front (the
same rule as §1), and a forged key fails the signature. This is the wire-level
enforcement of the identity §1 describes; it needs no libp2p dependency, so it is
built and tested with the rest of the workspace.

## 3. Initial sync — "how do I download the search data?"

A new node never downloads the whole index. It does a **snapshot sync**, analogous to
Ethereum's snap sync or Bitcoin's `assumeutxo`.

```
1. Fetch the latest SnapshotCommit          (tiny: 3 roots + committee signatures)
2. Verify ≥ ⅔ committee signatures          (trustless check)
3. Determine which shards I will host       (assignment via consistent hashing)
4. Fetch ONLY those shards' data            (chunked, content-addressed)
5. Verify every chunk against its shard_root(pull-path proofs; reject any mismatch)
6. Serve queries for my shards; optionally seed shards I don't keep
```

**Where the bytes come from:** not from a single server, but as a **content-addressed
bundle** — every chunk is named by its BLAKE3 hash and seeded by *many* peers (torrent /
IPFS style). Verification is one Merkle root check, so any source is safe to use.

**The genesis archive.** For the very first join, the network publishes a **genesis index
archive**: the corpus + index shards, chunked and content-addressed, released as a magnet
that any peer can seed. A joiner verifies it against epoch-0's `index_root` and then keeps
the slice it is assigned. Later joiners reuse the same mechanism against the *current*
epoch rather than genesis.

> Key point: **"download the search data" = download the commit + my slice**, not "download
> all search data." The index does not fit on (or belong on) one node, and that is a feature.

## 4. Staying updated — "how does everyone have current records?"

Updates ride on **epochs**.

```
epoch N commit ──gossip──▶ all peers learn new index_root
                                   │
        each node diffs local shard roots vs the new commit
                                   │
        for shards I host: fetch changed postings (Merkle diff)
                                   │
        verify each change against the NEW shard_root, apply
```

- **Announcement:** one small `SnapshotCommit` per epoch, gossiped (gossipsub).
- **Diff pull:** a node fetches only the *changed* postings for *its* shards — the Merkle
  trees give efficient diffing.
- **Verification:** every fetched change must prove inclusion under the new shard root.
  A node that can't verify simply doesn't apply it (and can report a fault).
- **No global flush:** query nodes keep a routing table + caches, not the corpus.

This is Bitcoin's "gossip the block, everyone validates" — except the "block" is one small
commit, and the state is **sharded**, so no single node validates/updates everything.

### 4.1 What a node actually stores

| Node kind | Stores |
|---|---|
| **Hoster** | its assigned shards × replica factor, plus erasure fragments of neighbors' shards |
| **Query node** | routing table, hot-response cache, committee state — not the corpus |
| **Validator** | current commit + proofs under dispute — not the corpus |
| **Crawler** | frontier + recent fetches — feeds the index, doesn't hold it |

So "everyone stores such information" is replaced by **"the network stores it; each node
stores a verifiable piece."** Erasure coding (`10+4`, see
[erasure.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/erasure.rs))
means a shard survives node loss without needing full copies everywhere.

### 4.2 Retention — what happens to pages nobody searches for?

A fair question: should the network *expire* content that gets few hits (a TTL or an
LRU for "cold" pages)? The honest answer is **no central TTL** — and that is a
deliberate P2P decision, not an omission. Here is where it actually stands today and
why retention belongs to economics, not a clock.

**What exists today.**

| Mechanism | File | What it does | Retention? |
|---|---|---|---|
| `CapacityGuard` | [capacity.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/capacity.rs) | a full hoster **refuses new writes** (`CapacityExceeded`) | a *back-pressure* valve, **not** eviction — nothing is ever deleted |
| Reputation decay | [book.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/book.rs) | `DEFAULT_DECAY = 0.9` per epoch | decays a node's *score*, not its *data* |
| Erasure (`10+4`) | [erasure.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/erasure.rs) | a blob survives losing any `parity` fraction of hosters | makes dropping *safe*, not forced |
| Edge pruning (planned) | [plans/03-phase-index-crawl.md](file:///Users/daisoncarino/Projects/p2p-search/plans/03-phase-index-crawl.md#L59) | cap link-graph edges per doc; prune by trust | bounds the **link graph**, not the document |

There is **no document/TTL retention policy in the code** — by design.

**Why a central TTL is the wrong tool for a P2P index.**

- **No one owns the clock.** A page is not "on" one node; it is a content-addressed blob
  held by whoever chose to hold it, plus erasure fragments elsewhere. No node can
  unilaterally expire a blob another node still wants — and shouldn't be able to.
- **Content addressing already makes dropping safe.** A page is named by its BLAKE3
  hash, so any node that *does* keep it keeps it correctly, and a joiner verifies
  whatever it pulls against the root. Low demand therefore needs **fewer replicas**, not
  zero — a drop is a re-replication hint, not a data loss.
- **"Few hits" is the wrong signal to act on.** A freshly crawled page has no hits yet
  and would be expired before anyone could ever find it — a TTL punishes exactly the
  long-tail content a decentralized search engine exists to keep reachable. Hit count is
  also gameable (fake traffic to evict a rival's page).

**What to use instead (the P2P answer).**

Retention is left to the peers' own incentives, which is how BitTorrent keeps rare
torrents alive without a central authority:

1. **Economic retention.** Hoster score is a function of proven storage, not popularity.
   A node that wants a page kept **pays to keep it** (staking / metered
   [`Meter::StorageProven`]), and a node that drops a shard it was paid to hold is
   slashed via the PoSt sweep ([post.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/post.rs)).
   Cold content survives where someone values it; hot content is over-replicated because
   many peers earn on it.
2. **Replication from demand.** Hot terms get more hosters (the planned *shard splitting
   for hot terms*, [plans/07-backlog.md](file:///Users/daisoncarino/Projects/p2p-search/plans/07-backlog.md#L28));
   cold shards shrink toward the erasure minimum and are rebuilt from parity when demand
   returns.
3. **Reputation, not eviction.** A node that habitually drops what it committed to loses
   score and routing weight — the penalty is *never chosen for data again*, rather than
   *deleted from the network*.
4. **Back-pressure over deletion.** `CapacityGuard` already makes a full node say "I'm
   useless right now" instead of silently evicting; the fix is more hosters, not data
   loss.

**The design rule, stated once:** *the network retains what peers are willing to store and
pay for; it does not expire what nobody has chosen to drop.* If demand for a page truly
falls to zero across every peer that holds it, the page fades because *no one is seeding
it* — the same graceful decay as a torrent with no seeders — not because a clock told it
to.

**Open decision (tracked).** Whether the protocol should ever *offer* an opt-in
"ephemeral" tier (a document a crawler marks as low-value, held without storage reward) is
an open economic question, not a code gap — it belongs with the metering/price design in
[plans/05-phase-consensus-econ.md](file:///Users/daisoncarino/Projects/p2p-search/plans/05-phase-consensus-econ.md#L27)
(`MeterBook` / `Rates`).

## 5. How new websites get (re)crawled

Crawling has its own bootstrap, mirroring the node-seed list: a **seed URL set**.

```
seed URLs ──▶ Frontier (dedup) ──▶ fetch ──▶ canonicalize ──▶ PoC sign
                   ▲                                              │
                   │ discovered links                             ▼
                   └────────────── new docs accepted into index (epoch diff)
```

- **Seed URLs** start the crawl — the crawl equivalent of seed *nodes*.
- **Frontier** ([crawler/lib.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-crawler/src/lib.rs))
  dedups and prioritizes; discovered links enqueue new targets.
- **PoC** ([proof-of-crawl.md](../protocols/proof-of-crawl.md)) signs each fetch so content
  can't be fabricated; re-fetch can falsify a lie.
- **Recrawl scheduling** adapts to change frequency (like a production crawl scheduler):
  fast-changing pages are revisited sooner; stable pages less often. Bounded by `robots`
  and rate limits.
- **Dedup** by `content_hash` avoids storing the same page twice.
- **Propagation:** accepted docs land in their term-shards; those shards' roots change; the
  next `SnapshotCommit` includes the change; peers pull it via §4. No separate "broadcast the
  new page" step is needed — the epoch commit *is* the propagation.

---

## 6. The whole picture in one table

| Question | Crypto analogue | Argus mechanism |
|---|---|---|
| What network is this? | genesis block hash | epoch-0 `SnapshotCommit` hash + seed list |
| Who is out there? | bootnodes → DNS seeds → addrman | seeds → DNS seeds → Kademlia DHT |
| Who has shard 42? | — (everyone has all state) | DHT **provider records** `ShardId → peers` |
| Initial download | initial block download / snap sync | **snapshot sync**: commit + my slice, root-verified |
| Staying current | gossip blocks, validate | gossip `SnapshotCommit`, pull shard **diff** |
| Who stores state | every full node | **nobody** — sharded + erasure, verified per slice |
| Where does content come from | — | **content-addressed bundle**, many seeders |
| Where does crawling start | — | **seed URL set** → frontier |

## 7. Open items (tracked)

- **Genesis archive distribution** — packaging the epoch-0 bundle and magnet. See
  [plans/07-backlog.md](../../plans/07-backlog.md#networking).
- **DHT provider-record sizing** at shard scale.
- **DNS seed operation** — who runs it, how it stays neutral.
- **Anti-eclipse** — enough DHT diversity that no one can surround a joining node.
- **Snapshot format versioning** — tied to `PROTOCOL_VERSION`.
