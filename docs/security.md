# Argus — Security Model & Posture

**Question this answers:** *how secured is Argus?* The honest answer depends on what is
actually built versus what is designed, so every mechanism below is labelled
**Shipped**, **Partial**, or **Specified / not wired**. Nothing here is aspirational
without being marked as such.

This document is the security companion to the [white paper](../WHITEPAPER.md)
(§2 principles, §12 threat model) and the [`Proof-of-*`](../docs/protocols/README.md)
specs. It reflects the `rust` branch's code, not the target design.

---

## 1. Trust model

Argus is built on one rule: **verify, don't trust.** A node never believes another node's
*claims* — only its *proofs*.

- **Content addressing.** Every byte is named by its BLAKE3 hash; a retrieval is valid
  only if the returned bytes re-hash to the promised digest
  ([crypto.rs](../crates/argus-core/src/crypto.rs),
  [proofs.rs](../crates/argus-storage/src/proofs.rs)).
- **Merkle proofs.** Answers carry inclusion proofs binding each result to a committed
  root ([merkle.rs](../crates/argus-core/src/merkle.rs)).
- **Provable fault, not opinion.** Misbehaviour is reduced to a falsifiable statement a
  validator checks deterministically → **slash the stake**. No tribunals, no VM.
- **No trusted third party.** There is no privileged mint, no admin key, no general-purpose
  chain — the consensus layer commits one snapshot root per epoch and nothing else.

### Assumptions the model rests on

| Assumption | Status |
|---|---|
| BLAKE3 is collision- and preimage-resistant | relied upon (standard) |
| A signature scheme binds identities to messages | **implemented** — Ed25519 ([signer.rs](../crates/argus-net/src/signer.rs)); only `Receipt`'s signature bytes are not yet verified (§4) |
| Byzantine committee weight is `< ⅓` of stake | design assumption (whitepaper §12.1) |
| Honest majority of *stake*, not of *nodes* | by design — selection is stake-weighted |

---

## 2. Adversary model

An adversary may (whitepaper §12.1):

- run many nodes (**Sybil**);
- lie about what it stored, served, or crawled;
- censor, delay, or drop messages;
- bribe or collude with up to `f < ⅓` of committee weight;
- observe everything.

It **cannot** forge BLAKE3 preimages or Ed25519 signatures — both are verified (§4).

---

## 3. Defence layers

Each row is an attacker goal and the mechanism that answers it, with how far it is built.

| Attacker goal | Mechanism | Where | Status |
|---|---|---|---|
| Delete data, claim to store it | PoSt random challenge → Merkle opening → slash | [post.rs](../crates/argus-storage/src/post.rs), [proofs.rs](../crates/argus-storage/src/proofs.rs) | **Shipped** (detection) |
| "Store once, claim 4 replicas" | PoRep per-replica tags + `detect_shared_tag` | [seal.rs](../crates/argus-storage/src/seal.rs) | **Shipped** (detection) |
| Charge for bytes, serve junk | PoR hash check on the returned bytes | [proofs.rs](../crates/argus-storage/src/proofs.rs) | **Shipped** |
| Feed a fake/forged index answer | Merkle proof per hit + min-agreement across hosters | [lib.rs](../crates/argus-query/src/lib.rs) | **Shipped** |
| Manipulate ranking | client-side re-rank over proven features; hoster never sets the final score | [scatter.rs](../crates/argus-query/src/scatter.rs), [rank.rs](../crates/argus-query/src/rank.rs) | **Partial** (BM25 only on the wire) |
| Link-farm gaming | content-hash-anchored trust graph (PageRank-style, zero baseline) | [trust.rs](../crates/argus-query/src/trust.rs) | **Partial** (graph core only) |
| Bribe "the top 15" | stake-weighted **sampling**, not top-N; unpredictable until seed reveal | [select.rs](../crates/argus-reputation/src/select.rs) | **Shipped** (selection), seed origin **not wired** |
| Sybil capture | minimum stake to answer + PoW at identity + recurring PoSt cost | [ticket.rs](../crates/argus-reputation/src/ticket.rs), [staking.rs](../crates/argus-econ/src/staking.rs) | **Shipped** (stake gating + registration PoW) |
| Eclipse (own the peer set) | per-subnet admission cap + diverse bootstrap + peer eviction + transport connection caps | [discovery.rs](../crates/argus-net/src/discovery.rs), [libp2p_transport.rs](../crates/argus-net/src/libp2p_transport.rs) | **Shipped** (per-subnet cap enforced over the wire) |
| Self-dealing inflation | settlement excludes self-consumption | [meter.rs](../crates/argus-econ/src/meter.rs) | **Partial** |
| Fill a node's disk | `CapacityGuard` refuses writes when full | [capacity.rs](../crates/argus-storage/src/capacity.rs) | **Shipped** |
| Serve corrupt bytes from disk | CAS re-verifies the hash on every read | [cas.rs](../crates/argus-storage/src/cas.rs) | **Shipped** |

> **The load-bearing caveat.** Detection *and* settlement are built, and a **running node** now
> drives them. `EpochLoop::settle`
> ([epoch.rs](../crates/argus-consensus/src/epoch.rs)) takes the detected faults, calls
> `StakeTable::slash` on each — seizing the node's **whole stake** — and folds the result
> into the epoch's `settlement_root` (tested: `faults_slash_the_full_stake_and_show_in_the_root`).
> The daemon's `validator` role arms the live loop that produces those faults: each epoch a
> [`ValidatorLoop`](../crates/argus-node/src/validator.rs) sweeps every hoster it knows with a
> PoSt challenge ([post.rs](../crates/argus-storage/src/post.rs)), credits the proofs, and calls
> `settle` — so slashing is exercised from a running node, not only a library call. The hoster's
> **serving half** is now wired: a peer can ask over the wire for a `Query` and a `Challenge`
> (answered with PoSt leaf openings), so this path is reachable over QUIC (§8).

---

## 4. Cryptographic foundation

| Primitive | Implementation | State |
|---|---|---|
| **BLAKE3-256** content hash | real (`blake3` crate) | **Shipped** |
| Merkle tree + inclusion proofs | real, tested (tamper fails) | **Shipped** |
| **Digital signatures** | real Ed25519 (`ed25519-dalek`) behind the `Signer` seam | **Shipped** ([signer.rs](../crates/argus-net/src/signer.rs)) |

Signatures are real and **verified** on every path that gates trust: the
[handshake](../crates/argus-net/src/handshake.rs) proves a peer holds the key behind the
`NodeId` it claims (network-gated, anti-replay), PoC admission verifies a
[`CrawledDoc`](../crates/argus-crawler/src/poc.rs) against its declared crawler, and
[`Committee::verify_commit`](../crates/argus-consensus/src/lib.rs) now checks the
`SnapshotCommit` `signature: Vec<u8>` bytes against each co-signer's public key over the
commit digest — a commit that names enough signer IDs but carries forged bytes is rejected,
not trusted. **The remaining gap is narrow:** the `Receipt.signature` payload field is still
not checked byte-for-byte. Identity is bound to connections, to a `CrawledDoc`, and to a
`SnapshotCommit`; a `Receipt` is not yet.

---

## 5. What is provable → slashable

Every proof pairs with a penalty ("proof ⇒ penalty"). Faults currently *detectable*:

- **PoSt** — a missing/forged opening, a nonce mismatch, silence, or a missed deadline
  ([post.rs](../crates/argus-storage/src/post.rs)).
  A forged proof, a deleted block, and a silent hoster each yield a `PostFault` (tested).
- **PoR** — returned bytes whose hash ≠ the promised hash ([proofs.rs](../crates/argus-storage/src/proofs.rs)).
- **PoRep** — the same tag presented for two distinct replicas
  ([seal.rs](../crates/argus-storage/src/seal.rs))
  — "one copy claimed as several" (tested).
- **Query proofs** — a hit whose Merkle inclusion fails against the committed
  `postings_root` ([lib.rs](../crates/argus-query/src/lib.rs)).
- **PoC** — the *signature* half is shipped: [`Indexer::admit`](../crates/argus-crawler/src/poc.rs)
  rejects a `CrawledDoc` whose signature fails against its declared crawler, and dedups by
  content hash (tested). The *cross-crawler disagreement* resolver is shipped too:
  [`resolve_disagreement`](../crates/argus-crawler/src/poc.rs) takes two crawlers' documents for
  one URL, re-fetches, and returns a provable fault when the re-fetch matches one side, a pending
  disagreement inside the challenge window, or an unresolved one when the window closes without
  proof (so only proven faults are slashable — tested). See
  [proof-of-crawl.md](protocols/proof-of-crawl.md).

All of these reduce to hash/Merkle/signature checks — objectively checkable, so no human
adjudication is needed.

---

## 6. Capture & spam resistance

- **Sampling, not top-N.** Committee selection is Efraimidis–Spirakis stake-weighted
  reservoir sampling, seeded by BLAKE3 — deterministic given a seed, unpredictable before
  it. There is no "the top 15" to bribe
  ([select.rs](../crates/argus-reputation/src/select.rs)).
- **Recurring cost.** Spam must be *stored* (PoSt, every epoch) and *bandwidth*-paid
  (PoR), so it carries a recurring cost, not a one-time one.
- **Content-anchored graph.** Trust edges point at **content hashes**, not URLs, and an
  unlinked page scores 0 — a two-page mutual-link farm cancels to zero
  ([trust.rs](../crates/argus-query/src/trust.rs)).
- **Reputation is soft, proofs are hard.** A wrong score can mis-rank, but it can never let
  a hoster lie past verification ([score.rs](../crates/argus-reputation/src/score.rs)).

---

## 7. How secured is Argus today — the honest scorecard

| Property | Verdict |
|---|---|
| Integrity of returned data | **Strong** — content-addressed + Merkle-verified end to end |
| Storage-fraud detection | **Strong** — PoSt sweep catches deletion, forgery, silence (tested) |
| Replication-inflation detection | **Present** — PoRep shared-tag detection (tested) |
| Erasure durability | **Present** — systematic Reed–Solomon `10+4`; rebuilds from any `10` of `14` (tested) |
| Ranking manipulation resistance | **Partial** — client re-ranks, but trust/quality not yet on the wire |
| Sybil resistance | **Present** — stake-gated + registration PoW ticket (both shipped & tested) |
| Byzantine consensus safety | **Prototype** — quorum math, commit-signature-byte verification, the epoch seed chain, and a propose/vote/commit BFT round all exist; the live node finalizes unsigned until its peer set is wired |
| Identity authentication | **Present** — Ed25519 identities; handshake, PoC admission, and commit co-signatures all verify the bytes; only `Receipt.signature` is not yet checked |
| Fault enforcement (slashing) | **Present** — `EpochLoop::settle` seizes the whole stake of provably faulty nodes (tested), and the daemon's `validator` role now runs the live fault-detection loop that calls it each epoch |
| Transport security | **Present** — the QUIC wire ships (`Libp2pNetwork`) with live discovery, and the daemon answers `CrawledDoc` / `Query` / `Challenge` requests over it |
| DoS / abuse resistance | **Partial** — per-client fixed-window rate limiting on `argus-api` (`429` + `Retry-After`); the p2p transport now caps connections per peer and per subnet (anti-eclipse) |
| Operational visibility | **Present** — `GET /metrics` runtime counters (requests, rate-limited, searches, faults) + `argus doctor` wiring self-check ([metrics.rs](../crates/argus-api/src/metrics.rs)); `argus doctor` exits non-zero on a broken layer |

**Bottom line:** the *verification* core is genuinely strong — data integrity and the
storage proofs are real, tested, and reduce cheating to a falsifiable statement — and the
*identity*, *consensus*, and *enforcement* layers are now substantially real too: Ed25519
identities, the signed handshake, the registration PoW ticket, cryptographic commit-signature
verification, stake slashing, and a running validator loop that detects faults and settles
slashes all ship and are tested. Epoch seed generation now ships for the live loop (the seed
chains from the prior commit's digest). The frontier has moved to the **network**: the
cross-crawler PoC resolver is the remaining consensus piece (the BFT round ships
for the loop's commit path; wiring it to the live peer set is outstanding, and the
QUIC transport and the daemon's per-request `CrawledDoc` / `Query` / `Challenge` handlers,
plus its HTTP query-role API at `api_bind`, now ship).
Treat Argus today as a **verifiable-storage research prototype with a real crypto core**, not
yet a hardened network.

---

## 8. Known gaps (not yet built)

Ordered roughly by security impact:

1. ~~**Commit-payload signature verification**~~ — **closed (P8).** Ed25519 exists and is
   verified on the handshake and PoC-admission paths, and
   [`Committee::verify_commit`](../crates/argus-consensus/src/lib.rs) **now verifies the co-signer
   signature bytes** over the commit digest against a caller-supplied
   [`Verifier`](../crates/argus-core/src/crypto.rs) registry, on top of the signer-ID quorum check.
   The one payload `signature` field still unchecked is `Receipt`'s (§4).
2. ~~**Live fault-detection loop**~~ — **closed (P8).** Slashing *execution* ships and is tested
   ([`EpochLoop::settle`](../crates/argus-consensus/src/epoch.rs) seizes the whole stake of a
   provably faulty node), and the daemon's `validator` role now runs a
   [`ValidatorLoop`](../crates/argus-node/src/validator.rs) that sweeps hosters with PoSt each
   epoch, turns failures into faults, and calls `settle` — so a running node detects faults and
   settles a slash. What remains is the hoster's *serving* half (item 5), which lets hosters be
   challenged over the wire.
3. **Epoch seed generation** — **closed for the live loop (P8).** The validator loop's
   [`SeedSource`](../crates/argus-node/src/validator.rs) derives each epoch's PoSt challenge
   seed from the **previous epoch's committed snapshot digest**
   (`SnapshotCommit::selection_seed`), so the seed is unpredictable before that commit and
   verifiable after — not a function of the epoch number. Before the first commit there is no
   previous digest, so it falls back to a per-node OS-entropy seed that is still epoch-keyed.
   The fallback is not yet chain-committed; a real deployment carries the previous commit in
   state and never needs it. Tests: `committing_an_epoch_chains_the_next_seed_from_its_digest`,
   `the_seed_for_an_epoch_is_not_a_function_of_the_epoch_alone`,
   `the_fallback_seed_is_random_per_process`.
4. **BFT round protocol — shipped for the loop's commit path (P8).** A real
   propose/vote/commit round now lives in
   [`round.rs`](../crates/argus-consensus/src/round.rs). The deterministic leader
   for an epoch is `leader_for` (a hash of the epoch and the committee's sorted
   ids), it proposes via `EpochLoop::propose`, every committee member signs the
   commit digest, and the commit finalizes only with quorum **plus**
   cryptographic verification of each signature (`BftRound::commit`). A partial
   vote set does not finalize; a forged or non-committee vote is rejected. The
   validator loop drives it when a committee is configured
   (`ValidatorLoop::with_committee`), and the live node still finalizes through
   its single-proposer path until peer keys are in a registry (see the note
   below). Tests: `round::tests::{quorum_finalizes_and_rejects_forged_or_foreign_votes,
   without_quorum_the_round_does_not_finalize, the_leader_is_deterministic_and_rotates}`
   and `validator::tests::the_loop_finalizes_a_quorum_commit_that_chains_the_next_seed`.
   *Remaining gap:* the live node builds its committee from the keys it **holds**,
   not from a peer-key registry. `Libp2pNetwork::peer_verifier_snapshot` reports
   each handshaked peer's verified key
   ([libp2p_transport.rs](../crates/argus-net/src/libp2p_transport.rs)), and
   `ValidatorLoop::with_peer_committee` / `retarget_committee` adopt a committee
   only when the loop holds keys for a quorum-able set — so a node that holds
   several keys (a devnet driver, or a test) runs the round, while a single-key
   node finalizes its commit unsigned until it holds more keys. A node cannot
   co-sign for a peer whose key it does not hold, so live multi-node finalization
   needs each validator to hold the committee keys or to exchange signed votes
   over the wire; that vote exchange is the remaining networking half of P8.
5. **libp2p transport's serving half** — **closed for the handlers (P8).** The QUIC wire
   ships (`Libp2pNetwork`), live discovery does too (seeds → DNS → Kademlia DHT provider
   records, keyed by `ShardId`), and the daemon's `CrawledDoc`, `Query`, and `Challenge`
   request handlers are wired ([`serving.rs`](../crates/argus-node/src/serving.rs) — a signed
   doc is verified with the peer's recovered public key and admitted into the index, a
   `Query` is answered from the index with proof-carrying hits, and a `Challenge` for a
   held shard is answered with PoSt leaf openings). The query role's **HTTP surface** now
   ships too: `api_bind` serves `/health`, `/search` (proof-carrying hits verified by a
   light client), `/stats`, and `/metrics` from the same index the wire handlers answer
   from ([`api.rs`](../crates/argus-node/src/api.rs)). Remaining: the hoster's shard
   placement feeding the validator commitments (TODO(host)).
6. **Cross-crawler PoC resolver** — PoC *signature* admission is shipped
   ([poc.rs](../crates/argus-crawler/src/poc.rs)); the two-crawler disagreement / challenge
   window is spec only.
7. **DoS surface** — the `argus-api` HTTP surface is rate-limited per client
   ([ratelimit.rs](../crates/argus-api/src/ratelimit.rs)), and the p2p transport now carries its own
   floor: connection caps (`connection_limits`) plus the per-[`SubnetId`] anti-eclipse admission rule
   ([discovery.rs](../crates/argus-net/src/discovery.rs)). Per-request **bandwidth** metering over the
   wire is the remaining piece.
8. **Query privacy** — queries are not yet blinded/oblivious.

The backend circuits item 4 and the crawler item 6 beyond the shipped wire — plus the
serving half and the remaining consensus gaps (items 3–5) — are consolidated and ordered as
**[P8 — Node serving loop + open protocol gaps](../plans/08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps)**.
The long tail of deferred ideas lives in [plans/07-backlog.md](../plans/07-backlog.md); an
external audit and fuzzing are gated before mainnet.

---

## 9. Verification posture

- **Gate:** `make lint` (`cargo fmt --check` + `clippy -D warnings`) and
  `cargo test --workspace --all-features` must be green; no phase closes without it.
- **Adversarial tests:** forged PoSt proof, deleted block, silent hoster, shared PoRep tag,
  tampered bytes, and tampered Merkle leaves are each asserted to fail closed.
- **`unsafe_code = "forbid"`** workspace-wide.

---

## 10. Reporting

Report suspected vulnerabilities privately to the maintainers before public disclosure.

---

## 11. Pre-audit readiness packet

The external audit ([plans/07-phase-hardening.md](../plans/07-phase-hardening.md)) is an
**out-of-band gate**: this section is the *repository's* side of it — everything an independent
reviewer needs to start, scoped so the review is bounded and reproducible. Engaging the
reviewer and their sign-off are steps the maintainers initiate outside the repo; nothing here
substitutes for that review.

**Frozen reference.** The §15 parameter set froze and was pinned at commit `d104af3`. Audit the
**current tip** of the `rust` branch for the shipped surface — the crypto core grew *after* the
freeze (the signed handshake landed in `e150397`), so a review pinned to `d104af3` alone would
miss it. Use `d104af3` to confirm the frozen constants are unchanged; any later change to a
frozen constant is a hard fork by definition.

**In scope** — the trust-critical paths, each with the invariant a reviewer should try to break:

| Area | Invariant to attack | Entry point |
|---|---|---|
| Content addressing | returned bytes re-hash to the promised digest | `argus-storage/src/cas.rs`, `argus-core/src/crypto.rs` |
| Merkle inclusion | a hit verifies only against the committed root; tampering fails closed | `argus-core/src/merkle.rs`, `argus-query/src/lib.rs` |
| Storage proofs | a deleted / forged / silent hoster is *detected* (PoSt, PoR, PoRep) | `argus-storage/src/{post,proofs,seal}.rs` |
| Erasure | any `10` of `14` shards rebuild the object | `argus-storage/src/erasure.rs` |
| Committee selection | sub-⅓ stake cannot capture a committee or reach a ⅔ quorum | `argus-reputation/src/select.rs`, `argus-consensus/src/lib.rs` |
| Ledger arithmetic | no negative mint/credit; the supply cap is honoured | `argus-econ/src/{ledger,token,staking}.rs` |
| Determinism | independent nodes agree byte-for-byte on selection and ranking | `argus-reputation/tests/determinism.rs`, `argus-query/tests/determinism.rs` |
| API abuse | the limiter is bounded and cannot be memory-amplified | `argus-api/src/ratelimit.rs` |
| Handshake authentication | a forged, replayed, or cross-network handshake is rejected before any payload is trusted | `argus-net/src/{handshake,signer}.rs` |
| Snapshot commit co-signatures | a commit that names enough signer IDs but carries forged signature bytes is rejected | `argus-consensus/src/lib.rs` |

**Explicitly out of scope** (specified, not built — see §4 and §8): wiring the BFT round to the
live peer set (the round itself ships for the loop's commit path) and the cross-crawler PoC
resolver. (Epoch-seed generation ships for the live loop; see §8.3.) `Receipt.signature` byte verification
is the one remaining unchecked signature. Findings that reduce to these known gaps are expected;
the audit's value is in the *shipped* verification core above — now including the signed handshake,
the registration PoW ticket, cryptographic commit-signature verification, and stake slashing driven
by the live validator loop.

**Reproduce the claims.**

- Gate: `make lint && make test` — every adversarial, fuzz, determinism, and pin test runs here.
- Fuzz harness: `argus-core/tests/fuzz.rs`, `argus-econ/tests/fuzz.rs` (deterministic; no nightly).
- Frozen-parameter pin: `cargo test -p argus-node --test frozen_params` (code ↔ white-paper §15).
- Devnet agreement: `make devnet` (two `argus-node` processes over QUIC; asserts the shared network id + a commit exchange).

**Requested deliverables.** A findings report with severity, a reproducible proof-of-concept per
finding, and a statement of which in-scope invariant was broken. Report privately first (§10).
