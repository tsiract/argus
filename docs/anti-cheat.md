# Anti-cheat — proving honest storage and answers

**Question this answers:** *how can the network prove a hoster isn't cheating — altering,
deleting, or faking the data it claims to store and serve?*

This is the narrative companion to the status matrix in [security.md §3/§5](security.md).
Here we explain the *mental model*; security.md keeps the shipped-vs-designed scorecard.

## The one rule

**Verify, don't trust.** A node never believes another node's *claims* — only its *proofs*.
Every result is bound to a committed root and re-hashed, so "cheating" is reduced to a
falsifiable statement a validator checks deterministically — and then slashes.

## Three cheats, three proofs

```mermaid
flowchart LR
    c1["Cheat 1<br/>deleted it, claims to store it"] -->|"PoSt"| p1["random per-epoch challenge<br/>→ Merkle opening vs shard root"]
    c2["Cheat 2<br/>one copy billed as many"] -->|"PoRep"| p2["per-replica tags<br/>detect_shared_tag"]
    c3["Cheat 3<br/>serves tampered bytes"] -->|"PoR"| p3["re-hash returned bytes<br/>vs promised content_hash"]
    c4["Cheat 4<br/>lies about the index"] -->|"Merkle"| p4["per-hit inclusion proof<br/>vs postings_root"]
```

| Cheat | Proof | Mechanism | Where |
|---|---|---|---|
| Deleted / never stored, but claims to | **PoSt** (Proof of Spacetime) | validators issue a *random leaf* challenge each epoch; the hoster must return a Merkle opening against the shard root. Random-but-unpredictable ⇒ you must hold the *whole* object, not a cached slice. | [post.rs](../crates/argus-storage/src/post.rs), [proofs.rs](../crates/argus-storage/src/proofs.rs) |
| One physical copy billed as several | **PoRep** (Proof of Replication) | per-replica tags derived at seal time (`tag_i = H(commitment ‖ replica_i ‖ hoster)`); `detect_shared_tag` flags two "replicas" sharing a tag. | [seal.rs](../crates/argus-storage/src/seal.rs) |
| Served wrong / tampered bytes | **PoR** (Proof of Retrievability) | the returned bytes are re-hashed against the promised `content_hash` (`BLAKE3` of canonical bytes); the hoster returns a receipt. | [proofs.rs](../crates/argus-storage/src/proofs.rs) |
| Lied about what's in the index | **per-hit Merkle inclusion** | every hit carries a proof binding it to the committed `postings_root`; a fabricated hit fails to verify. | [lib.rs](../crates/argus-query/src/lib.rs) |

## The structural guarantee

The decisive property is **root-binding**, and it is what makes "altered storage" detectable
rather than merely *claimed* to be detectable:

```mermaid
flowchart TD
    shards["every shard's postings_root"] --> ir["index_root"]
    ir --> sc["SnapshotCommit — co-signed by the committee (≥ ⅔ stake)"]
    sc --> rule["any alteration of stored data changes a leaf → changes the root → a forged opening fails verification"]
```

A hoster cannot swap, truncate, or substitute content without changing a root that the
committee has already co-signed. So a falsified proof doesn't just *look* wrong — it is
**objectively** wrong, checkable by anyone, with no human adjudication.

## The teeth: proof ⇒ penalty

Every proof pairs with a penalty. On a provably verified fault, the whole stake is seized
([staking.rs](../crates/argus-econ/src/staking.rs)):

```mermaid
flowchart LR
    fault["provable fault<br/>PoSt · PoR · PoRep · bad commit sig"] --> slash["StakeTable::slash — seize stake"] --> settle["folded into the epoch's settlement_root"]
```

Because the penalty exceeds the value of any single cheat, cheating is always strictly worse
than cooperating. Self-dealing is also excluded at settlement, so fake-work loops mint nothing.

## Status — and the load-bearing caveat

Detection is **shipped and tested**, and settlement *execution* now ships too:

- [`EpochLoop::settle`](../crates/argus-consensus/src/epoch.rs) takes the faults the sweeps
  produce (`PostFault`, query `Fault`), calls `StakeTable::slash` on each — seizing the **whole
  stake** — and folds the result into the epoch's `settlement_root` (tested:
  `faults_slash_the_full_stake_and_show_in_the_root`).
- The **live node loop** now drives it from a running node: the daemon's `validator` role arms a
  [`ValidatorLoop`](../crates/argus-node/src/validator.rs) that sweeps every hoster it knows with a
  PoSt challenge each epoch, turns each failed sweep into a fault, and calls `settle`. The
  hoster's **serving half** now ships too — the daemon answers `Query` and `Challenge` over the
  wire (a held shard's challenged leaves are opened; a missing shard is silent, which the verifier
  records as a fault). Adversarial *network timing* (unpredictable challenges, deadlines,
  silence) is still exercised in-process.

The full shipped-vs-designed scorecard lives in [security.md §3](security.md) and
[§5](security.md); the per-protocol specs are under [protocols/](protocols/README.md).
