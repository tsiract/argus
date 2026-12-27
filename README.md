<div align="center">

# ⟠ ARGUS

### The all-seeing, peer-to-peer search network

**Own the index. Prove the answer. Get paid for the truth.**

*Named for* **Argus Panoptes** — the hundred-eyed giant who never slept, one eye always open.
*Every hoster is an eye. The network never blinks.*

<br/>

[![CI](https://github.com/tsiract/argus/actions/workflows/ci.yml/badge.svg)](https://github.com/tsiract/argus/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](rust-toolchain.toml)
[![Protocol](https://img.shields.io/badge/protocol-v1-6f42c1.svg)](WHITEPAPER.md)
[![Status](https://img.shields.io/badge/status-scaffold-yellow.svg)](plans/00-roadmap.md)

<br/>

[White Paper](WHITEPAPER.md) · [Architecture](docs/architecture.md) · [Roadmap](plans/00-roadmap.md) · [Economics](docs/economics.md)

</div>

---

## What is Argus?

Argus is a **decentralized web search engine** you can join as a peer. Instead of one
company owning the crawl, the index, and the ranking, Argus splits those jobs across
the network:

- **Crawlers** fetch and sign web documents.
- **Hosters** store the crawl corpus plus term-sharded index slices, and answer queries.
- **Query nodes** fan a question out to a committee of hosters and re-rank the answers.
- **Validators** check the proofs behind every claim and settle OBOL.

Consumers of Argus are **AI agents and tooling** first — software that can, and *should*,
re-verify every answer rather than trust a brand. So Argus returns **structured,
provenance-rich, cryptographically provable** results, never a bare list of links.

> **The design thesis:** search is not a service you sell, it is a *verifiable economic
> machine*. If every hoster must stake value (OBOL) to answer, and must produce a Merkle
> proof for every byte it hands back, then cheating costs more than cooperating. Truth
> becomes the profit-maximising strategy.

---

## Why "higher than Google"?

| | Google | **Argus** |
|---|---|---|
| Who owns the index | One company | Every hoster (you) |
| Who ranks results | A secret model | An open, re-computable function |
| Can you verify an answer | No — trust us | Yes — Merkle proofs + receipts |
| Can you earn from search | No | Yes — OBOL for storage, retrieval, crawl |
| Can it be censored from one desk | Yes | No — no single point of control |
| Who it serves | Humans reading links | **Agents that verify, then act** |

The name is the promise: Argus never sleeps and never turns a blind eye — in mythology,
a hundred eyes meant you could never sneak past him. Here, that is a hundred hosters each
proving they did their job.

---

## Quickstart

```bash
# 1. Build (stable toolchain, edition 2024)
make release               # or: cargo build --release --workspace

# 2. Run a node (hoster + query) on the dev loop
make dev                   # hoster+query daemon, API on 127.0.0.1:8080
make serve                 # self-hosted single-node engine + UI on 127.0.0.1:8080

# 3. Ask something
curl 'http://127.0.0.1:8080/health'
curl 'http://127.0.0.1:8080/search?q=proof+of+retrieval&limit=5'

# 4. Inspect operator state
cargo run -q -p argus-cli -- status
cargo run -q -p argus-cli -- repute --faults 2
```

Sizing for any of these — CPU, RAM, disk, ports — is in
[docs/requirements.md](docs/requirements.md).

Run a whole local network with Docker:

```bash
make build     # build the container image (ghcr.io/tsiract/argus)
make up        # docker compose up --build -d
make down

make devnet    # two argus-node processes over real QUIC; asserts a commit exchange
```

Publish the image to the GitHub Container Registry (needs `docker login ghcr.io`):

```bash
make push      # multi-arch (linux/amd64, linux/arm64) → ghcr.io/tsiract/argus
```

Or run a single container directly — P2P on `4001/udp`, API/UI on `8080/tcp`, data
in the `argus-data` volume:

```bash
make run       # docker run with ports + data volume mapped
```

---

## Host your own search engine (no network required)

Argus also runs as a **single-node** search engine on your own box — no consensus, no
sharding, and **no earning**. One process, one index, served at one address:

```bash
make serve          # http://127.0.0.1:8080 — search UI + JSON API
```

Opening that address gives you a familiar search page (the `web/` assets). It reuses the
*same* building blocks as the network, so behavior is consistent:

- **Google-signature metadata** — each page is read the way an indexer expects: `<title>`,
  `<meta name="description">`, `robots`/`googlebot`, `canonical`, `hreflang`, `viewport`,
  charset, `<html lang>`, Open Graph, Twitter cards, JSON-LD, and feed links.
- **Per-site feed following** — Argus discovers each site's advertised RSS/Atom/JSON feed
  (`<link rel="alternate" type="application/rss+xml">`), then polls it **conditionally**
  (`ETag` / `Last-Modified`) and **incrementally** (new items only) under a politeness
  policy, instead of blindly re-crawling the whole site.

From the Host console in the UI, or with `curl`:

```bash
# index a page and follow its links (breadth-first; same-host, capped at 100 pages)
curl -X POST localhost:8080/crawl -H 'content-type: application/json' \
     -d '{"url":"https://blog.rust-lang.org/"}'

# bound the walk: 2 hops, at most 50 pages, following links across hosts
curl -X POST localhost:8080/crawl -H 'content-type: application/json' \
     -d '{"url":"https://blog.rust-lang.org/","depth":2,"max_pages":50,"same_host":false}'

# follow a feed, then ingest whatever is new
curl -X POST localhost:8080/feeds -H 'content-type: application/json' \
     -d '{"feed_url":"https://blog.rust-lang.org/feed.xml","kind":"rss"}'
curl -X POST localhost:8080/feeds/poll
```

Docker: `docker run --rm -p 8080:8080 --entrypoint argus-api ghcr.io/tsiract/argus:latest`.

---

## Workspace layout

Argus is a single Cargo workspace; every concern is an independent, testable crate.

```
crates/
  argus-core         ids, hashes (BLAKE3), Merkle, config, wire types   ← the spine
  argus-net          P2P transport (libp2p QUIC/gossipsub, opt-in) + mock
  argus-storage      capacity guard, content-addressed store, erasure, Proof-of-*
  argus-index        term-sharded inverted index + forward/link graph
  argus-crawler      frontier, dedup, normalization, page-meta + RSS/Atom/JSON feed parsing
  argus-query        scatter-gather + client-side verification + BM25 + site-optimization ranking
  argus-consensus    BFT committee, epoch snapshots, quorum
  argus-econ         OBOL ledger, metering, staking, slashing
  argus-reputation   score + stake-weighted committee selection
  argus-node         the daemon (bin) — wires the roles together
  argus-api          HTTP search API + self-hosted local engine & UI (bin)
  argus-cli          operator CLI (bin)
web/                 self-hosted search UI (static assets, served by argus-api)
```

Read the reasoning in [docs/architecture.md](docs/architecture.md); the build order lives in
[plans/00-roadmap.md](plans/00-roadmap.md).

---

## The Proof-of-\* family

Trustless search needs *proof that work happened*. Argus composes four:

| Protocol | Question it answers | Where it lives |
|---|---|---|
| **Proof-of-Crawl (PoC)** | "Did a crawler really fetch this page, unmodified?" | [docs/protocols/proof-of-crawl.md](docs/protocols/proof-of-crawl.md) |
| **Proof-of-Replication (PoRep)** | "Is this a fresh, independent copy?" | [docs/protocols/proof-of-replication.md](docs/protocols/proof-of-replication.md) |
| **Proof-of-Spacetime (PoSt)** | "Are you still holding my data, right now?" | [docs/protocols/proof-of-spacetime.md](docs/protocols/proof-of-spacetime.md) |
| **Proof-of-Retrieval (PoR)** | "Did you actually serve the bytes you charged for?" | [docs/protocols/proof-of-retrieval.md](docs/protocols/proof-of-retrieval.md) |

Cheating is not *detected by opinion* — it is a **provable fault** that triggers **slashing**.
See [docs/ranking.md](docs/ranking.md) for how ranking resists manipulation (BM25 + a
**site-optimization** quality term + a link graph anchored to content hashes).

---

## Cold start, solved head-on

A fifteen-eyes network does not exist on day one. Argus runs in three explicit
**bootstrap phases** ([docs/bootstrap/cold-start.md](docs/bootstrap/cold-start.md)):

| Phase | Committee | Trust posture | Incentives |
|---|---|---|---|
| **Genesis** | 3 | seed validators trusted | heavy subsidies to seed supply |
| **Growth** | 7 | quorum ramping | subsidies taper |
| **Mature** | 15 | fully trustless | market-rate, no privileges |

The committee never shrinks; it *grows into* the target as real stake appears.

---

## How you find the network and download data

Like any crypto network, Argus bootstraps in three layers: a **genesis** (the epoch-0 commit
hash + seed multiaddrs baked into the client) → **discovery** (DNS seeds → Kademlia DHT
`ShardId → peers` provider records) → **sync** (gossip the epoch `SnapshotCommit`, then pull
only the shard **diff** you host, verified against the committed root).

You never download "the whole index." A new node fetches the latest commit, verifies ≥⅔
committee signatures, and pulls **only its assigned shards** as a content-addressed bundle
(seeded by many peers, verified with one Merkle root check). Storage is the *union* of peers,
not any single node. Full detail: [docs/bootstrap/joining-and-sync.md](docs/bootstrap/joining-and-sync.md).

---

## Economics in one paragraph

**OBOL** is the network's work-token — the coin you place with the ferryman to move
data. Hosters **stake** OBOL to be eligible; they **earn** OBOL for proven storage
(PoSt), proven retrieval (PoR), and accepted crawls (PoC); they are **slashed** on proven
faults. Supply is fixed at 1,000,000,000 OBOL (accounted in micro-units). There is **no
general smart-contract VM** — the chain does exactly one thing per epoch: co-sign a
`SnapshotCommit` of the index state. Detail: [docs/economics.md](docs/economics.md).

---

## Development

```bash
make test     # cargo test --workspace
make lint     # fmt --check + clippy -D warnings  (the CI gate)
make check    # fast type-check
make dev      # run the node (CRANELIFT=1 on nightly for faster compiles)
```

The workspace is `unsafe_code = "forbid"`, `#![deny(missing_docs)]`-friendly, and lints
clean with warnings denied in CI.

---

<div align="center">

**Argus sees everything. Prove it, and get paid.**

`MIT · © 2026 Saitama`

</div>
