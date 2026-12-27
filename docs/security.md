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
  ([crypto.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/crypto.rs),
  [proofs.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs)).
- **Merkle proofs.** Answers carry inclusion proofs binding each result to a committed
  root ([merkle.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/merkle.rs)).
- **Provable fault, not opinion.** Misbehaviour is reduced to a falsifiable statement a
  validator checks deterministically → **slash the stake**. No tribunals, no VM.
- **No trusted third party.** There is no privileged mint, no admin key, no general-purpose
  chain — the consensus layer commits one snapshot root per epoch and nothing else.

### Assumptions the model rests on

| Assumption | Status |
|---|---|
| BLAKE3 is collision- and preimage-resistant | relied upon (standard) |
| A signature scheme binds identities to messages | **the scheme is not yet implemented** (§4) |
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

It **cannot** forge BLAKE3 preimages or signatures (subject to §4 for the latter).

---

## 3. Defence layers

Each row is an attacker goal and the mechanism that answers it, with how far it is built.

| Attacker goal | Mechanism | Where | Status |
|---|---|---|---|
| Delete data, claim to store it | PoSt random challenge → Merkle opening → slash | [post.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/post.rs), [proofs.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs) | **Shipped** (detection) |
| "Store once, claim 4 replicas" | PoRep per-replica tags + `detect_shared_tag` | [seal.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs) | **Shipped** (detection) |
| Charge for bytes, serve junk | PoR hash check on the returned bytes | [proofs.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs) | **Shipped** |
| Feed a fake/forged index answer | Merkle proof per hit + min-agreement across hosters | [lib.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs) | **Shipped** |
| Manipulate ranking | client-side re-rank over proven features; hoster never sets the final score | [scatter.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/scatter.rs), [rank.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/rank.rs) | **Partial** (BM25 only on the wire) |
| Link-farm gaming | content-hash-anchored trust graph (PageRank-style, zero baseline) | [trust.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/trust.rs) | **Partial** (graph core only) |
| Bribe "the top 15" | stake-weighted **sampling**, not top-N; unpredictable until seed reveal | [select.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/select.rs) | **Shipped** (selection), seed origin **not wired** |
| Sybil capture | minimum stake to answer + PoW at identity + recurring PoSt cost | [staking.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs) | **Partial** (stake gating; PoW not implemented) |
| Self-dealing inflation | settlement excludes self-consumption | [meter.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs) | **Partial** |
| Fill a node's disk | `CapacityGuard` refuses writes when full | [capacity.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/capacity.rs) | **Shipped** |
| Serve corrupt bytes from disk | CAS re-verifies the hash on every read | [cas.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/cas.rs) | **Shipped** |

> **The load-bearing caveat.** Detection is built; *enforcement is not fully wired*. Faults
> (`PostFault`, query `Fault`) are produced but not yet fed to `StakeTable::slash` — that
> connection is the epoch settlement loop (§8).

---

## 4. Cryptographic foundation

| Primitive | Implementation | State |
|---|---|---|
| **BLAKE3-256** content hash | real (`blake3` crate) | **Shipped** |
| Merkle tree + inclusion proofs | real, tested (tamper fails) | **Shipped** |
| **Digital signatures** | `Signer` trait only — **no Ed25519/secp256k1 implementation exists** | **Not wired** |

**This is the single most important gap.** Wire messages (`Receipt`, `CrawledDoc`,
`SnapshotCommit`) carry `signature: Vec<u8>` fields, but nothing verifies them:
`Committee::verify_commit` checks that *signer IDs* carry quorum stake, not that the
signature bytes are valid. Until a concrete signature scheme is wired, **peer identity is
not cryptographically bound to messages** — the proofs below still hold (they are
hash/Merkle based), but authorship and identity are not yet authenticated.

---

## 5. What is provable → slashable

Every proof pairs with a penalty ("proof ⇒ penalty"). Faults currently *detectable*:

- **PoSt** — a missing/forged opening, a nonce mismatch, silence, or a missed deadline
  ([post.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/post.rs)).
  A forged proof, a deleted block, and a silent hoster each yield a `PostFault` (tested).
- **PoR** — returned bytes whose hash ≠ the promised hash ([proofs.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs)).
- **PoRep** — the same tag presented for two distinct replicas
  ([seal.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs))
  — "one copy claimed as several" (tested).
- **Query proofs** — a hit whose Merkle inclusion fails against the committed
  `postings_root` ([lib.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/lib.rs)).
- **PoC** — crawler-fetch disagreement — **spec only**; the wire type exists
  ([wire.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/wire.rs))
  but no verifier is implemented.

All of these reduce to hash/Merkle checks — objectively checkable, so no human adjudication
is needed.

---

## 6. Capture & spam resistance

- **Sampling, not top-N.** Committee selection is Efraimidis–Spirakis stake-weighted
  reservoir sampling, seeded by BLAKE3 — deterministic given a seed, unpredictable before
  it. There is no "the top 15" to bribe
  ([select.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/select.rs)).
- **Recurring cost.** Spam must be *stored* (PoSt, every epoch) and *bandwidth*-paid
  (PoR), so it carries a recurring cost, not a one-time one.
- **Content-anchored graph.** Trust edges point at **content hashes**, not URLs, and an
  unlinked page scores 0 — a two-page mutual-link farm cancels to zero
  ([trust.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-query/src/trust.rs)).
- **Reputation is soft, proofs are hard.** A wrong score can mis-rank, but it can never let
  a hoster lie past verification ([score.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/score.rs)).

---

## 7. How secured is Argus today — the honest scorecard

| Property | Verdict |
|---|---|
| Integrity of returned data | **Strong** — content-addressed + Merkle-verified end to end |
| Storage-fraud detection | **Strong** — PoSt sweep catches deletion, forgery, silence (tested) |
| Replication-inflation detection | **Present** — PoRep shared-tag detection (tested) |
| Erasure durability | **Present** — systematic Reed–Solomon `10+4`; rebuilds from any `10` of `14` (tested) |
| Ranking manipulation resistance | **Partial** — client re-ranks, but trust/quality not yet on the wire |
| Sybil resistance | **Partial** — stake-gated; PoW identity ticket not implemented |
| Byzantine consensus safety | **Prototype** — quorum math exists; no BFT protocol, no seed generation |
| Identity authentication | **Weak** — signatures not implemented or verified |
| Fault enforcement (slashing) | **Not wired** — detection exists, execution does not |
| Transport security | **Mock only** — libp2p is a stub |
| DoS / abuse resistance | **Partial** — per-client fixed-window rate limiting on `argus-api` (`429` + `Retry-After`); no p2p-transport limits yet |
| Operational visibility | **Present** — `GET /metrics` runtime counters (requests, rate-limited, searches, faults) + `argus doctor` wiring self-check ([metrics.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-api/src/metrics.rs)); `argus doctor` exits non-zero on a broken layer |

**Bottom line:** the *verification* core is genuinely strong — data integrity and the
storage proofs are real, tested, and reduce cheating to a falsifiable statement. The
*enforcement* and *identity* layers are the frontier: signatures, slashing execution, the
real transport, and the BFT loop are specified but not yet built. Treat Argus today as a
**verifiable-storage research prototype**, not a hardened network.

---

## 8. Known gaps (not yet built)

Ordered roughly by security impact:

1. **Signatures** — no concrete scheme; `Signer` trait unimplemented; wire signatures
   unverified (§4).
2. **Slashing execution** — `StakeTable::slash` is never called from a detected fault; no
   settlement loop ([staking.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs)).
3. **Epoch seed generation** — committee/challenge unpredictability needs an unpredictable
   seed; its origin is not implemented.
4. **Real BFT consensus** — only quorum math; no propose/vote/commit rounds
   ([lib.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs)).
5. **libp2p transport** — `PeerNetwork` is a mock; the real backend returns `FeatureDisabled`.
6. **PoC verifier** — proof-of-crawl is spec + wire type only.
7. **DoS surface** — the `argus-api` HTTP surface is rate-limited per client
   ([ratelimit.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-api/src/ratelimit.rs)),
   but the p2p transport has no connection/bandwidth limits yet.
8. **Query privacy** — queries are not yet blinded/oblivious.

The backlog tracks these in [plans/07-backlog.md](../plans/07-backlog.md); an external audit
and fuzzing are gated before mainnet.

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

**Frozen reference.** Audit the tip of the `rust` branch at the parameter freeze — commit
`d104af3`, where the §15 parameter set was frozen and pinned. Rebuild from that commit, not
`main` (docs); any later change to a frozen constant is a hard fork by definition.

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

**Explicitly out of scope** (specified, not built — see §4 and §8): concrete signatures and
signature verification, slashing *execution*, epoch-seed generation, a real BFT loop, the
libp2p transport, and the PoC verifier. Findings that reduce to these known gaps are expected;
the audit's value is in the *shipped* verification core above.

**Reproduce the claims.**

- Gate: `make lint && make test` — every adversarial, fuzz, determinism, and pin test runs here.
- Fuzz harness: `argus-core/tests/fuzz.rs`, `argus-econ/tests/fuzz.rs` (deterministic; no nightly).
- Frozen-parameter pin: `cargo test -p argus-node --test frozen_params` (code ↔ white-paper §15).
- Devnet agreement: `make devnet` (N nodes on one genesis; asserts the shared network id + top hit).

**Requested deliverables.** A findings report with severity, a reproducible proof-of-concept per
finding, and a statement of which in-scope invariant was broken. Report privately first (§10).
