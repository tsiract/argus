# The `Proof-of-*` Family

Trustless search requires **proof that work happened**. Argus composes four protocols.
They are complementary, not alternatives — together they cover the whole life of a byte:
*how it entered*, *how many copies exist*, *that it persists*, and *that it was served*.

| Protocol | Question | Verifier | Fault if | What it protects |
|---|---|---|---|---|
| [PoC](proof-of-crawl.md) | "Did a crawler really fetch this, unmodified?" | any peer (re-fetch) | hashes disagree beyond tolerance | index integrity |
| [PoRep](proof-of-replication.md) | "Is this a fresh, independent replica?" | validator | two replicas share a tag | storage-reward inflation |
| [PoSt](proof-of-spacetime.md) | "Are you still holding it, now?" | validator (random challenge) | challenge fails / times out | durability |
| [PoR](proof-of-retrieval.md) | "Did you serve the bytes you charged for?" | consumer | receipt fails hash-check | retrieval payment |

## How they compose

```
   crawl                 store                  persist                serve
 ┌────────┐          ┌──────────┐           ┌──────────┐          ┌──────────┐
 │  PoC   │─────────▶│  PoRep   │──────────▶│  PoSt    │─────────▶│  PoR     │
 │ signed │          │ per-copy │  (every   │ random   │          │ receipt  │
 │ fetch  │          │  tag     │   epoch)  │ challenge│          │ + settle │
 └────────┘          └──────────┘           └──────────┘          └──────────┘
      │                    │                      │                     │
      └────────────────────┴──────────┬───────────┴─────────────────────┘
                                       ▼
                              provable fault ▶ SLASH
```

Every protocol, on failure, produces a **falsifiable statement** a validator can check
deterministically. That statement triggers **slashing** in
[`argus-econ`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs).
Proofs without consequences are theatre; here every proof is backed by collateral.

## Shared machinery

- **Content addressing:** `Hash = BLAKE3(bytes)`
  ([crypto.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/crypto.rs)).
- **Merkle inclusion:** one implementation, shared by index and storage
  ([merkle.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/merkle.rs)).
- **Challenge/response wire types:** `Challenge`, `ChallengeResponse`, `LeafOpening`,
  `Receipt` ([wire.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/wire.rs)).
- **Verification helpers:** `verify_retrieval`, `verify_storage_challenge`, `replica_tag`
  ([proofs.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-storage/src/proofs.rs)).

## Design rule

> A protocol is only as strong as the penalty for failing it. PoC, PoRep, PoSt, and PoR are
> each paired with one or more slash conditions. If you add a proof, add its slash.
