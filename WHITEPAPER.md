<div align="center">

# Argus White Paper

### A Verifiable, Peer-to-Peer Search Network

**Version 1.0 — Draft** · Protocol `ARGUS/1` · *December 2026*

`Saitama` · MIT License

</div>

---

## Abstract

Web search today is a **centralised trust monopoly**. One operator crawls the web, keeps
the index private, ranks with a secret model, and returns answers a consumer cannot
verify. This is efficient, and it is also a single point of censorship, manipulation,
and rent extraction. As the primary consumers of search shift from humans reading links
to **autonomous AI agents that must act on the result**, an unverifiable answer becomes
an unacceptable answer.

**Argus** is a peer-to-peer search network in which crawling, storage, indexing, and
ranking are performed by economically-motivated peers, and in which **every claim a peer
makes is backed by a cryptographic proof and a stake that can be seized for lying.** We
show that (i) storage and retrieval can be validated with a family of `Proof-of-*`
protocols; (ii) ranking can be made manipulation-resistant by anchoring it in content
hashes and a link graph that is expensive to forge; (iii) cheating can be reduced to a
*provable fault* that triggers *slashing*, so honesty is the profit-maximising strategy;
and (iv) the "few peers" problem is addressed with explicit, incentive-shaped **bootstrap
phases** that let a 3-eye network grow into a 15-eye one without sacrificing soundness.

This document specifies the system, its threat model, its economic model, and its
roadmap. It is deliberately implementation-linked: each claim maps to code in this
repository and to a plan in [`plans/`](plans/00-roadmap.md).

---

## Table of contents

1. [Problem](#1-problem)
2. [Design principles](#2-design-principles)
3. [System overview](#3-system-overview)
4. [Actors and roles](#4-actors-and-roles)
5. [Data model](#5-data-model)
6. [The Proof-of-\* family](#6-the-proof-of--family)
7. [Indexing](#7-indexing)
8. [Query and ranking](#8-query-and-ranking)
9. [Reputation and committee selection](#9-reputation-and-committee-selection)
10. [Consensus](#10-consensus)
11. [Economic model (OBOL)](#11-economic-model-obol)
12. [Threat model and anti-cheat](#12-threat-model-and-anti-cheat)
13. [Good-faith vs. scam content](#13-good-faith-vs-scam-content)
14. [Cold start](#14-cold-start)
15. [Parameters](#15-parameters)
16. [Roadmap](#16-roadmap)
17. [Related work](#17-related-work)
18. [Glossary](#18-glossary)

---

## 1. Problem

A search engine must do four things: **crawl** the web, **store** what it crawled,
**index** it for lookup, and **rank** matches. Centralised engines do all four
privately. Decentralising any one of them naively fails:

- **Storage without proof** → a "hoster" can claim to hold a shard it deleted, then
  return nothing (or worse, garbage) when queried. The user's original requirement —
  *"a hoster's server shall throw an error if there's no enough space; no data being
  returned means they're useless and can degrade their own"* — is exactly a
  **proof-of-storage** problem.
- **Crawling without proof** → a peer can fabricate a page, or silently alter one, to
  poison the index (spam, censorship, or targeted disinformation).
- **Ranking without verification** → a peer can lie about relevance, or Sybil the
  network to drown out honest results.
- **Payment without accountability** → a consumer pays for a retrieval that never
  happened, or a hoster serves bytes and is never paid.

Argus's whole architecture is a response to these four failure modes.

---

## 2. Design principles

1. **Verify, don't trust.** Every byte returned is accompanied by a proof that it is the
   byte that was promised, addressed by its **BLAKE3** content hash.
2. **Provable fault, not opinion.** Misbehaviour is reduced to a falsifiable statement a
   validator can check deterministically. Fault → **slash the stake**. There are no
   "reputation tribunals" deciding who lied.
3. **Skin in the game.** To answer, a hoster must **stake OBOL**. The cost of cheating
   must exceed its payoff.
4. **Client-side finality of ranking.** The consumer (or its query node) **re-ranks
   locally** over verifiable features. A hoster's *scores* are never trusted; only its
   *proofs* are.
5. **No general-purpose chain.** The consensus layer does exactly one thing per epoch:
   commit a snapshot of the index root. Complexity is the enemy of auditability.
6. **Monotone growth of trust.** The network **starts small and gets trustless**, rather
   than pretending day-one decentralisation.

---

## 3. System overview

```
          crawl                 store + index               answer
 ┌───────────────┐    ┌───────────────────────────┐   ┌─────────────────────┐
 │   Crawlers    │───▶│        Hosters            │◀──│   Query nodes       │
 │ fetch + sign  │    │ shards, blobs, PoSt/PoR   │   │ scatter-gather +    │
 │ (PoC)         │    │ stake OBOL                │   │ verify + re-rank    │
 └───────┬───────┘    └─────────────┬─────────────┘   └──────────┬──────────┘
         │                          │                            │
         │            ┌─────────────▼─────────────┐              │
         └───────────▶│      Validators           │◀─────────────┘
                      │ verify proofs, slash,     │
                      │ co-sign epoch SnapshotCommit
                      └───────────────────────────┘
                                   │
                          one commit per epoch:
                          Merkle root of index + ledger
```

An **epoch** is a fixed wall-clock window (default §15). Each epoch, validators co-sign a
`SnapshotCommit` binding the current index root, the stake table, and settlement. Between
epochs, hosters answer queries continuously and settle asynchronously.

---

## 4. Actors and roles

A single process may hold several roles (see `Role` in
[config.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/config.rs)).

| Role | Incentive | Proof obligation |
|---|---|---|
| **Crawler** | OBOL per accepted document | **Proof-of-Crawl** — signed fetch |
| **Hoster** | OBOL for storage + serving | **PoSt / PoR / PoRep** |
| **Query node** | Fees from consumers; also earns as hoster | must **verify**, violates nothing by re-ranking |
| **Validator** | block/epoch rewards + fees | co-sign only valid snapshots; slash provable faults |

**Consumers** are AI agents and tooling. They either (a) run a query node themselves, or
(b) pay a query node in OBOL / a stable channel. Note the user's economic rule: *a hoster
does not earn for serving its own clients* — self-dealing is excluded at settlement
(§11.5), which removes a trivial inflation loop.

---

## 5. Data model

### 5.1 Content addressing

Every byte blob is identified by `Hash = BLAKE3(canonical_bytes) ∈ {0,1}^256`
([crypto.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/crypto.rs)).
This gives deduplication for free and makes "did you return the right bytes?" a
one-equation check.

### 5.2 Documents and ids

A **document** is a crawled web object: `DocId` is a UUIDv7 (time-sortable), `content_hash`
is the blob hash of its canonicalized bytes. A `CrawledDoc`
([wire.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/wire.rs))
carries `doc_id`, `url`, `content_hash`, and a crawler **signature**.

### 5.3 Shards

The index is partitioned by **term** into `S = 2^16` shards: `ShardId = H(term) mod S`.
Storage replicas are partitioned by **content** into Reed–Solomon `10+4`
([erasure.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/erasure.rs)).

### 5.4 Merkle commitments

Two Merkle trees anchor everything
([merkle.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/merkle.rs)):

- **Index tree** — leaves are postings; committed per shard, folded into the epoch root
  ([snapshot.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/snapshot.rs)).
- **Storage tree** — leaves are (replica) data blocks; committed per stored blob, used by
  PoSt/PoR challenges.

---

## 6. The Proof-of-\* family

Argus composes four proofs. Each is specified in full in `docs/protocols/`; this section
gives the shape and the security intuition.

### 6.1 Proof-of-Crawl (PoC)

*"Did a crawler really fetch this, unmodified?"*
The crawler signs `(url, content_hash, timestamp, crawler_id)` and gossips it with the
blob. Peers can **re-fetch** the URL and compare hashes; a mismatch beyond a tolerance
window for dynamic pages is a provable fault. Multi-crawler agreement on a hash over an
epoch strengthens confidence. Spec: [proof-of-crawl.md](docs/protocols/proof-of-crawl.md).

### 6.2 Proof-of-Replication (PoRep)

*"Is this a fresh, independent copy, or the same copy pointed at twice?"*
Each replica is sealed with a **distinct tag** derived from `(commitment, replica_index,
hoster_id)`; two physical copies must produce different tags. This prevents the classic
"store once, claim four" attack that would inflate storage rewards.
Spec: [proof-of-replication.md](docs/protocols/proof-of-replication.md).

### 6.3 Proof-of-Spacetime (PoSt)

*"Are you still holding it, right now?"*
Periodically a validator issues a **random challenge**: it picks random leaf indices and
demands the Merkle path for each. The hoster answers within a deadline. Missing the
deadline, or failing the inclusion proof, is a **provable fault → slash**.
Spec: [proof-of-spacetime.md](docs/protocols/proof-of-spacetime.md).

### 6.4 Proof-of-Retrieval (PoR)

*"Did you actually serve the bytes you charged for?"*
A `Receipt` ([wire.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/wire.rs))
records `(query_id, doc_id, content_hash, bytes, served_at, hoster_id)` plus a signature
and a byte-range commitment. The consumer confirms delivery; the receipt is settled
against the hoster's stake. A disputed receipt that fails hash-check is a fault.
Spec: [proof-of-retrieval.md](docs/protocols/proof-of-retrieval.md).

> **Composition.** PoC proves *what* entered the corpus, PoRep proves *how many copies*
> exist, PoSt proves they *persist*, and PoR proves they were *delivered*. Together they
> let a validator reconstruct, for any OBOL payout, exactly which physical work it paid
> for.

---

## 7. Indexing

The index is a **term-sharded inverted index** plus a **forward/link graph**.

- **ShardMap** ([shard.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-index/src/shard.rs)):
  deterministic `term → ShardId`. Determinism matters: every peer agrees which hosters
  *should* hold a term, so "I don't have that shard" is checkable against assignment.
- **InvertedIndex** ([inverted.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-index/src/inverted.rs)):
  postings of `(DocId, tf, positions)` per term, with `postings_root` and `shard_root`
  Merkle commitments so any posting can be proven included.
- **ForwardIndex** ([forward.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-index/src/forward.rs)):
  `DocRecord` per document + a **reverse link graph**. Crucially, links point at
  **content hashes**, not URLs — so anchor text cannot be fabricated without also
  fabricating the target's bytes (§8.3).

Index updates are batched into epochs; the epoch's `SnapshotCommit` is the Merkle fold of
all shard roots.

---

## 8. Query and ranking

### 8.1 Scatter-gather

A query node normalizes the query
([normalize.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-crawler/src/normalize.rs)),
computes the involved shards, and fans out to the peers holding them
([query/lib.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs)).
Hosters return `Hit`s with proofs; the query node aggregates with a **minimum-agreement**
rule ([`ResponseAggregator`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs))
and **verifies every included posting** against the shard root.

### 8.2 Ranking

The final score is computed **client-side** from verifiable features:

```
score(d, q) = w_bm25 · BM25(d, q)  +  w_trust · Trust(d)
```

- **BM25** is a deterministic function of the (proven) postings — the same inputs always
  reproduce the same score, so a hoster cannot secretly boost a document.
- **Trust(d)** is derived from the link graph (§8.3).

The critical rule: **a hoster reports features, never scores.** Even a malicious Hoster
cannot manipulate the final order, because the consumer recomputes it from proven
features. See [rank.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/rank.rs).

### 8.3 Manipulation-resistant trust

Classic PageRank is cheap to fake: spin up ten thousand pages that link to each other.
Argus anchors trust in **content**, which is expensive to fake:

- Edges are `content_hash → content_hash`, so a farm must **actually host** every node's
  bytes, which it must then **PoSt for** every epoch — a recurring, slashable cost.
- The graph is a **snapshot-committed** object; retroactively adding edges is a fork, not
  a silent edit.
- Trust contribution is damped by hoster **stake weight** and **reputation** (§9), so a
  cheap Sybil farm cannot outweigh an honest, staked cluster.

This is why the user's instinct — *"ranking to avoid hackers and perpetrators"* — is
structural here rather than a moderation afterthought.

---

## 9. Reputation and committee selection

### 9.1 Reputation score

A hoster's score blends availability, retrieval success, latency, and — multiplicatively
decaying — **proven faults**
([score.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/score.rs)):

```
score = clamp( w_a·availability + w_r·retrieval − w_l·latency_penalty ) · decay^proven_faults
```

Faults are *exponential* poison: one provable lie is far worse than one slow response.

### 9.2 Committee selection — why not "top 15"?

Selecting the **top-15 by score** is exactly the wrong move: it is a **capture surface**.
An attacker who briefly tops the leaderboard owns the committee. Instead Argus selects 15
by **stake-weighted reservoir sampling** (Efraimidis–Spirakis), seeded per epoch
([select.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/select.rs)):

> Each candidate draws `key = u^(1/w)` with `u ~ U(0,1)`; the 15 largest keys form the
> committee. Larger stake → higher chance, but **any** staked peer can be chosen, and the
> membership is unpredictable until the seed is revealed.

This gives **proportional-fair representation** instead of winner-take-all, and makes
targeted bribery of "the 15" impossible because *which* 15 is unknown in advance. The
seed comes from the previous epoch's commit, so selection is deterministic yet
unmanipulable in advance.

---

## 10. Consensus

Argus runs a small **BFT committee** ([consensus/lib.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs))
that co-signs exactly one object per epoch:

```
SnapshotCommit {
  epoch, index_root, stake_root, settlement_root, signatures[≥ ⅔ committee weight]
}
```

- **Quorum** is ⅔ of committee stake ([`Committee::has_quorum`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs)).
- There is **no general VM**. "Smart contracts" are a known attack surface and a known
  complexity sink; Argus deliberately omits them. Disputes are resolved by deterministic
  proof checks, not by executing arbitrary code.
- Liveness is safe under the usual BFT assumptions (`f < ⅓` Byzantine weight). Between
  commits the network keeps serving reads; the commit only finalizes *state transitions*
  (settlement, slashing, index root).

---

## 11. Economic model (OBOL)

### 11.1 Token

`OBOL` is the work-token, denominated in **micro-OBOL** (`1 OBOL = 1_000_000 µOBOL`).
Fixed supply: **1,000,000,000 OBOL**
([token.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/token.rs)).
The name is deliberate: in myth, *obols* were placed with the dead to pay passage — here,
the token pays for the **passage of data**.

### 11.2 Earning (proof-of-work, honest kind)

| Action | Proof | Paid from |
|---|---|---|
| Store a shard for an epoch | PoSt passed | storage subsidy + consumer prepay |
| Serve a retrieval | PoR receipt settled | consumer fee |
| Submit an accepted crawl | PoC | crawl subsidy |
| Validate an epoch | co-sign | epoch reward + fees |

This is the user's *"token of work"*: value is minted against **physical, verifiable
resource consumption**, not against a hash race.

### 11.3 Staking and slashing

Hoster/validator eligibility requires a **stake**
([staking.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs)).
A **provable fault** slashes the stake
([`StakeTable::slash`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs)):

- failed PoSt challenge → slash
- PoR receipt failing hash-check → slash
- PoC contradiction beyond tolerance → slash

Slashing is the enforcement arm of every proof above.

### 11.4 Metering

`MeterBook` ([meter.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs))
turns `Meter` events (`StorageProven`, `RetrievalServed`, `CrawlAccepted`) into `Payout`s
at epoch close, using `Rates`. The `Ledger`
([ledger.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/ledger.rs))
implements mint/credit/transfer/burn with explicit overdraft rejection (a bug class we
test for directly).

### 11.5 Self-dealing exclusion

Per the original requirement, **a hoster earns nothing when its own client consumes its
own hoster.** Settlement drops payouts where `consumer_id == hoster_id` (or where both
are controlled by the same sybil cluster — approximated by shared stake/payout
addresses). This removes a trivial "pay yourself to mint" inflation loop.

### 11.6 Supply and emission

Fixed supply, and the subsidy is **cap-bounded** — no epoch may push the running total past
`TOTAL_SUPPLY_MICRO`. Its shape is phase-parameterised by
[`epoch_emission`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/token.rs):
a flat, heavy subsidy in **Genesis**, a geometric **halving** taper through **Growth**, and
an **asymptotic tail** in **Mature** that decays toward — but never past — the 1e9 cap.
Emission is therefore **front-loaded to bootstrap supply** without ever becoming a cliff:
there is no privileged mint, and the fixed cap means total supply can never be exceeded. At
the proposed 600 s epoch the schedule is still emitting after 100 years.

---

## 12. Threat model and anti-cheat

### 12.1 Adversary capabilities assumed

- Can run many nodes (**Sybil**).
- Can lie about what it stored, served, or crawled.
- Can censor, delay, or drop messages.
- Can bribe or collude with up to `f < ⅓` committee weight.
- Cannot forge BLAKE3 preimages or Ed25519 signatures.

### 12.2 Attack → mitigation

| Attack | Mitigation |
|---|---|
| **Storage fraud** (claim to store, delete data) | PoSt random challenges → slash |
| **Dedup fraud** ("store once, claim 4 replicas") | PoRep per-replica tags |
| **Retrieval fraud** (charge, don't serve) | PoR receipt + consumer confirmation |
| **Content poisoning** (fake/alter pages) | PoC signed fetch + re-fetch disagreement |
| **Sybil capture of committee** | stake-weighted **sampling** (not top-N) + PoW at identity |
| **Ranking manipulation** | client-side re-rank over proven features; hoster never sets score |
| **Link-farm gaming** | content-hash-anchored graph + recurring PoSt cost to keep edges |
| **Self-dealing inflation** | settlement excludes self-consumption (§11.5) |
| **Bribery of "the 15"** | committee membership unpredictable until seed reveal |
| **Long-range / silent history rewrite** | snapshot-committed roots = fork, not edit |

### 12.3 Sybil cost

Identity registration requires a **proof-of-work ticket** and a **minimum stake** to
answer queries. Together these make mass identity cheap to *create* but expensive to
*profit from*: unused Sybils pay PoSt/uptime costs with no income, and any provable lie is
slashed. The economics — not a moderation team — are the filter.

---

## 13. Good-faith vs. scam content

The user's requirement — *"how we will feed in good-faith records than scam
informations"* — is answered on three levels:

1. **Provenance over opinion.** Argus does not adjudicate "truth". It makes the *origin
   and integrity* of every record verifiable: who crawled it, when, with what signature.
   Consumers decide trust; they are not asked to believe a rank.
2. **Cost as a spam tax.** Because every hosted byte must be PoSt-maintained and every
   edge must point at real content, bulk spam carries a **recurring** cost rather than a
   one-time one. Spam stops scaling.
3. **Signals, not verdicts.** The link graph, multi-crawler agreement, and reputation are
   exposed as **verifiable signals**; a consumer (or its agent) can weight them. A
   higher-level reputation/allowlist layer can be built *on top* without weakening the
   base protocol's verifiability — the base never has to be "right", only *honest about
   what it can prove*.

---

## 14. Cold start

*"Maybe the project won't work if there are few in the network?"* — a real risk, answered
structurally. Trust and incentives are **phase-parameterised**
([config.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/config.rs),
[docs/bootstrap/cold-start.md](docs/bootstrap/cold-start.md)):

| Phase | Committee `k` | Quorum | Trust posture | Emission |
|---|---|---|---|---|
| **Genesis** | 3 | 2/3 of 3 | seed validators privileged | heavy subsidy |
| **Growth** | 7 | 2/3 of 7 | quorum ramping | tapering |
| **Mature** | 15 | 2/3 of 15 | none | tiny asymptotic tail |

Transitions are triggered by **real stake and peer count**, not by a date. Because the
committee only **grows**, soundness never regresses; and because Genesis validators are
**explicitly** privileged (and their privilege **expires**), the bootstrap is honest about
its own centralization instead of hiding it. See
[`BootstrapPhase::committee_size`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/config.rs).

How a *new* peer actually finds this network and pulls the data — genesis identity, DNS
seeds and Kademlia discovery, the initial snapshot download, and per-epoch shard diffs — is
specified in [docs/bootstrap/joining-and-sync.md](docs/bootstrap/joining-and-sync.md). In
short: a joiner fetches the latest `SnapshotCommit`, verifies ≥⅔ signatures, and downloads
**only the shards it will host** as a content-addressed bundle, verified against the
committed `index_root`. No node holds the whole index; the network does.

---

## 15. Parameters

The **frozen v1 parameter set**. Every value below is a `pub const` (or a genesis
field) in the crate named in the last column; the code's copy of this table is
pinned by the `frozen_params` test in `argus-node`, so changing a constant
without amending this table fails CI — and the table cannot drift from the code
unnoticed. These are consensus and economic values fixed at genesis: tuning any
of them is a hard-fork decision, not a runtime option.

| Symbol | Meaning | Frozen v1 | Code |
|---|---|---|---|
| `PROTOCOL_VERSION` | wire version | `1` | `argus-core` |
| `REPUTATION_COMMITTEE_SIZE` | mature committee size | `15` | `argus-core` |
| `BOOTSTRAP_MIN_COMMITTEE_SIZE` | genesis committee size | `3` | `argus-core` |
| `MAINNET_SHARD_COUNT` (`S`) | term-shard count | `2^16` | `argus-core` / genesis |
| `LOCAL_SHARD_COUNT` | throwaway local network | `16` | `argus-core` |
| `EPOCH_SECS` | commit window | `600 s` | `argus-core` |
| `QUORUM_FRACTION` | finality threshold | `⅔ stake` | `argus-consensus` |
| `ErasureConfig` | RS data + parity | `10 + 4` | `argus-storage` |
| `DEFAULT_REPLICAS_PER_SHARD` | custodians per shard | `3` | `argus-index` |
| `MIN_STAKE_PER_PEER_MICRO` | stake floor to join | `100 OBOL` | `argus-core` |
| `SEED_PRIVILEGE_STAKE` | bootstrap seed weight | `1_000` | `argus-consensus` |
| `MIN_ANSWER_STAKE_MICRO` | stake floor to answer | `10 OBOL` | `argus-reputation` |
| `DEFAULT_TICKET_DIFFICULTY_BITS` | registration proof-of-work | `16` bits | `argus-reputation` |
| `GROWTH_STABLE_EPOCHS` | Genesis → Growth window | `8` | `argus-core` |
| `MATURE_STABLE_EPOCHS` | Growth → Mature window | `16` | `argus-core` |
| `GENESIS_EPOCH_SUBSIDY_MICRO` | emission at genesis | `5 000 OBOL` | `argus-econ` |
| `HALVING_INTERVAL_EPOCHS` | epochs per halving | `4 000 000` | `argus-econ` |
| `MATURE_TAIL_DIVISOR` | mature-tail emission divisor | `1 000 000` | `argus-econ` |
| `TOTAL_SUPPLY_MICRO` | OBOL supply cap | `1e9 OBOL` | `argus-econ` |
| `MICRO_PER_OBOL` | denomination | `1e6` | `argus-econ` |
| `DEFAULT_DECAY` | per-epoch reputation retention | `0.9` | `argus-reputation` |
| `PAGE_WEIGHT` | page-vs-site quality blend | `0.65` | `argus-query` |

The shard id space is `u16`, so `MAINNET_SHARD_COUNT` is exactly `2^16` — every
shard id stays representable — and the count is carried in the genesis record so
term→shard placement is globally agreed. The two bootstrap-ramp windows
(`GROWTH_STABLE_EPOCHS`, `MATURE_STABLE_EPOCHS`) are thresholds a fresh network
passes *through* exactly once, never back.

---

## 16. Roadmap

The full, phased build plan lives in [`plans/00-roadmap.md`](plans/00-roadmap.md).
Summary:

1. **Foundation** — core types, crypto, config, CI/Docker. *(largely present)*
2. **Storage** — capacity guard, CAS, erasure, PoSt/PoR/PoRep.
3. **Index & crawl** — shard map, inverted/forward index, frontier, PoC.
4. **Query** — scatter-gather, verification, BM25 + trust ranking, HTTP API.
5. **Consensus & econ** — committee, snapshots, ledger, metering, staking.
6. **Reputation & bootstrap** — scoring, weighted selection, phase ramps.
7. **Hardening & mainnet** — testnets, audits, parameter freeze.

---

## 17. Related work

- **BitTorrent / IPFS** — content addressing and P2P delivery; Argus adds *paid,
  slashable* service and a search/ranking layer.
- **Filecoin (PoRep/PoSt)** — the proof family Argus adapts for storage durability.
- **Bitcoin / Ethereum** — staking, slashing, and Sybil economics; Argus deliberately
  omits a general VM.
- **Merkle-indexed search / DeSearch** lines of work — verifiable index commitments; Argus
  combines them with economic enforcement.
- **BM25 / Okapi** and **PageRank** — the ranking primitives, made manipulation-resistant
  by content anchoring and client-side recomputation.

---

## 18. Glossary

| Term | Meaning |
|---|---|
| **Argus** | The network; named for Argus Panoptes, the all-seeing giant |
| **OBOL** | The work-token; micro-OBOL is its smallest unit |
| **Hoster** | A peer that stores and serves index/corpus, staked in OBOL |
| **Epoch** | Fixed window after which state is committed |
| **Shard** | A term-partitioned slice of the inverted index |
| **Committee** | Epoch-selected set of hosters (`k = 3, 7, or 15`) |
| **Provable fault** | A falsifiable misbehaviour a validator can check deterministically |
| **Slash** | Seize a peer's stake as punishment for a provable fault |
| **PoC/PoRep/PoSt/PoR** | The four `Proof-of-*` protocols (§6) |

---

<div align="center">

*Own the index. Prove the answer. Get paid for the truth.*

`MIT · © 2026 Saitama`

</div>
