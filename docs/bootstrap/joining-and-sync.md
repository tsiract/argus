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
