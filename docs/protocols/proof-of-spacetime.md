# Proof-of-Spacetime (PoSt)

**Question:** *Are you still holding my data, right now?*

Storage is not a moment, it is a duration. PoSt is the recurring heartbeat that proves a
hoster keeps the data it was paid to keep — the embodiment of the user's requirement:

> *a hoster's server shall throw an error if there's no enough space, no data being returned,
> means they're useless and can degrade their own.*

## 1. Mechanism — random challenge

Each epoch, a validator issues a `Challenge`:

```
Challenge {
    shard:      ShardId,
    blob_root:  Hash,          // Merkle root of the stored blob
    indices:    Vec<u32>,      // random leaf positions
    deadline:   Timestamp,
    nonce:      u64,           // unpredictable before reveal
}
```

The hoster answers with a `ChallengeResponse` containing, for each challenged index, a
**Merkle inclusion proof** (a `LeafOpening`):

```
ChallengeResponse {
    shard:   ShardId,
    openings: Vec<LeafOpening>,   // one per challenged index
    hoster:  NodeId,
    signature: Signature,
}
```

Verified by [`verify_storage_challenge`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs)
against `blob_root`.

## 2. Why random, why now

- **Random indices** mean the hoster cannot precompute answers for a fixed set; it must
  keep the whole blob to answer any position.
- **A deadline** forces the data to be *online and local* — no "fetch it from a friend in
  time" unless the friend is fast enough for every challenge, which the network can be
  tuned to make uneconomical.
- **A fresh nonce** prevents replaying a previous epoch's answer.

## 3. Reward & slashing

- **Reward:** a `Meter::StorageProven` event per epoch per proven shard
  ([meter.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs)).
- **Slash:** missing the deadline, or failing an inclusion proof, is a **provable fault** →
  [`StakeTable::slash`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs).

The user's phrasing — *"no data returned means the hoster is useless and its own standing
degrades"* — is implemented *exactly* here: no answer ⇒ fault ⇒ reputation decays and stake
is seized.

## 4. Capacity pressure

PoSt plus the [`CapacityGuard`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/capacity.rs)
creates the right pressure:

- If a hoster is full, `admit()` refuses new writes with `CapacityExceeded` (an explicit
  error, never a silent drop).
- If a hoster *over-promises* and later evicts to free space, its next PoSt challenge
  **fails** → slash.

So a hoster cannot profit by accepting more than it can durably hold.

## 5. Cheap-verification asymmetry

PoSt must be **cheap to verify** (a handful of Merkle paths) and **expensive to cheat**
(holding the whole blob, 24/7, plus recomputing on demand). This asymmetry is what lets one
validator police many hosters per epoch.

## 6. Open questions

- Challenge frequency vs. measurement cost (backlog).
- Penalizing *partial* availability gracefully (transient network blips) vs. hard slashing.
- Sampling density needed to make "hold a fraction and bet on not being asked" uneconomical.
