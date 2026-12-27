# Proof-of-Replication (PoRep)

**Question:** *Is this a fresh, independent copy of the data — or the same copy pointed at
twice?*

PoRep exists to stop the classic storage-inflation attack: store a blob **once**, claim to
hold **four replicas**, and collect four times the storage reward. It is the reason
storage rewards can be paid per *replica* at all.

## 1. The attack

Without PoRep, a hoster answers a storage challenge by reading the same bytes and claiming
they are four separate replicas. A naive "do you have the bytes?" check passes trivially,
because it *does* have the bytes — once.

## 2. The construction

Each replica is **sealed** with a **replica tag** derived from data unique to that replica:

```
tag_i = H( commitment ‖ replica_index i ‖ hoster_id )
```

Implemented by [`replica_tag`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs),
with the store-time `tag → root` bookkeeping and fault detection in
[`seal`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs)
([`seal_replicas`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs),
[`SealRegistry`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs),
[`detect_shared_tag`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/seal.rs)).
Because `replica_index` and `hoster_id` enter the hash, two *physical* copies of the same
data under the same hoster must produce **different** tags, and a single stored copy
**cannot** answer for two distinct tags without a shared tag — which `detect_shared_tag`
flags as a fault.

## 3. Verification

For replica `i`, the validator:

1. derives `tag_i`,
2. requests a **sealed opening** at a random position,
3. checks the opening is consistent with `tag_i` and the committed Merkle root.

The same opening **cannot** satisfy two different `tag_i` unless the hoster actually holds
(or recomputes) two sealed replicas.

## 4. Reward & slashing

- **Reward:** storage income scales with the number of *proven-distinct* replicas.
- **Slash:** presenting one physical copy as multiple replicas (shared tag) is a
  **provable fault** → slash.

## 5. Interaction with PoSt

PoRep proves *distinctness at seal time*; PoSt (see [proof-of-spacetime.md](proof-of-spacetime.md))
proves *persistence over time*. Together:

- **PoRep** answers "did you really make N copies?"
- **PoSt** answers "are those N copies still here?"

## 6. Cost model note

PoRep sealing is deliberately **expensive to fake and cheap to verify** — the same
asymmetry that makes Filecoin-style proofs work. The expense is paid *once per replica* by
the honest hoster and *cannot be amortised* by an attacker claiming more replicas than it
holds.

## 7. Open questions

- Sealing cost vs. hoster hardware floor (backlog).
- Whether to bind `hoster_id` to a hardware attestation or leave it purely economic.
