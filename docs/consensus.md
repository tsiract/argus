# Consensus

Argus runs a small **Byzantine-fault-tolerant committee** whose only job is to co-sign
**one object per epoch**: a `SnapshotCommit`. There is no general-purpose virtual machine,
no arbitrary contract execution, and no separate fee market for computation. Search needs
*verifiable state*, not *programmable state*.

## 1. The epoch

An **epoch** is a fixed wall-clock window (proposed: 600 s). During an epoch:

- hosters serve queries and accumulate PoR receipts,
- crawlers submit signed documents (PoC),
- validators issue PoSt challenges,
- meter events accrue against each peer.

At epoch close, validators settle and produce a commit.

## 2. SnapshotCommit

```
SnapshotCommit {
    epoch:          Epoch,
    index_root:     Hash,   // Merkle fold of all shard roots
    stake_root:     Hash,   // commitment to the StakeTable
    settlement_root:Hash,   // commitment to net payouts/slashes
    signatures:     Vec<(NodeId, Signature)>, // ≥ ⅔ committee weight
}
```

Built by [`SnapshotBuilder`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/snapshot.rs),
which folds each shard's Merkle root into the epoch's `index_root`. A commit is final when
the signatures reach **quorum** as computed by
[`Committee::has_quorum`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs).

## 3. Committee

A [`Committee`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs)
is the epoch-selected set of hosters (size `k = 3 / 7 / 15` by phase). Members are ordered
by **descending stake** for deterministic leadership rotation. Membership itself is chosen
by *stake-weighted sampling*, not by top-N score — see the white paper §9 and
[`select_committee`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/select.rs).

## 4. Quorum and safety

- **Quorum:** `⅔` of committee **stake** (not headcount), configurable via
  `quorum_fraction`.
- **Safety:** with `f` Byzantine weight, safety holds while `f < ⅓`
  ([`Committee::verify_commit`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-consensus/src/lib.rs)
  recomputes the signed weight).
- **Liveness:** commits require `≥ ⅔` participating weight. Genesis runs `k=3`, so
  `2/3` of 3 = 2 signatures — the smallest workable quorum.

## 5. Why no VM

A general smart-contract VM would:

- expand the attack surface enormously (the history of contract exploits speaks for
  itself),
- make "is this snapshot valid?" an *arbitrary computation* instead of a *deterministic
  proof check*,
- introduce gas metering that competes with the actual cost model (storage/retrieval).

Argus instead resolves disputes by **checking proofs**: a PoSt failure, a bad PoR receipt,
a PoC contradiction. These are decidable, cheap, and auditable. Logic that would otherwise
be a contract becomes **protocol-enforced settlement** in `argus-econ`.

## 6. Determinism

Committee selection is seeded from the **previous epoch's commit**, so:

- everyone can *verify* the selection after the seed is known,
- **nobody** can *predict* (and therefore bribe) the selection before the seed is revealed.

`SnapshotCommit` roots make retroactive edits a **fork**, not a silent rewrite: any peer
holding an older commit can detect history divergence.

## 7. Failure modes

| Failure | Handling |
|---|---|
| Committee member offline | its stake weight simply isn't counted; quorum may still be met |
| Split committee (< ⅔) | no commit this epoch; reads continue, settlement defers |
| Provable fault discovered post-commit | next epoch's `settlement_root` carries the slash |
| Index root disagreement | commit fails; the correct root is the one whose postings verify |

Reads never block on consensus. Search latency is a *network* property; finality is a
*settlement* property, and they are decoupled on purpose.
