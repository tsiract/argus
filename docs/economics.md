# Economics (OBOL)

Argus's token is **OBOL**, named for the coin the dead were given to pay the ferryman for
passage. Here it pays for the **passage of data**: storage kept, bytes served, pages
crawled, epochs validated.

## 1. Unit & supply

- `1 OBOL = 1_000_000 µOBOL` (micro-OBOL) — all internal accounting is integer µOBOL
  ([token.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/token.rs)).
- **Fixed supply: 1,000,000,000 OBOL** (`TOTAL_SUPPLY_MICRO`).
- A genesis subsidy (`GENESIS_EPOCH_SUBSIDY_MICRO`) is released during Genesis/Growth and
  **tapers to zero** by Mature.

Using integers (never floats) for balances removes a whole class of rounding/overflow
bugs; the [`Ledger`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/ledger.rs)
rejects overdrafts explicitly.

## 2. How value is earned (the "token of work")

The user's question — *how do users earn their own token of work* — has a precise answer:
**value is minted against physical, verifiable resource consumption**, never against a
hash race.

| Action | Proof required | Income |
|---|---|---|
| Store a shard for an epoch | PoSt passed | storage subsidy + consumer prepay |
| Serve a retrieval | PoR receipt settled | consumer fee |
| Submit an accepted crawl | PoC | crawl subsidy |
| Validate an epoch | ≥ ⅔ co-sign | epoch reward + fees |

Each row maps to a `Meter` variant
([wire.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/wire.rs))
and is turned into a `Payout` by
[`MeterBook`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs).

## 3. Staking

To be *eligible* to answer or validate, a peer commits **stake**
([staking.rs](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs)).
Stake does three jobs:

1. **Eligibility** — zero-stake peers are not selected.
2. **Selection weight** — larger stake ⇒ higher (but not guaranteed) committee chance.
3. **Collateral** — the thing that gets taken when you lie.

## 4. Slashing

A **provable fault** seizes stake
([`StakeTable::slash`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/staking.rs)):

| Fault | Detected by |
|---|---|
| Failed PoSt challenge | validator random challenge |
| PoR receipt fails hash-check | consumer confirmation |
| PoC contradiction | multi-crawler disagreement beyond tolerance |
| Invalid index root | postings fail Merkle verification |

Slashing is the *enforcement arm* of every protocol in the `Proof-of-*` family. Without
slashing, proofs are advisory; with it, lying is strictly dominated by honesty.

## 5. Self-dealing exclusion

Per the original requirement:

> *hosters earn points, but when their own clients use their own hosters then we don't need it.*

At settlement, payouts where `consumer_id == hoster_id` (or where both resolve to the same
stake/payout identity) are **dropped**. Otherwise a peer could "pay itself" to mint OBOL
from nothing — a trivial inflation loop. Excluding self-consumption keeps emission tied to
*external* demand.

## 6. Metering & the settlement root

```
Meter events ──MeterBook::settle──▶ Payouts ──Ledger──▶ balances
                                                 │
                                        folded into settlement_root
                                        (part of SnapshotCommit)
```

Rates live in [`Rates`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/meter.rs)
so they can be tuned by governance within bounds without touching the accounting code.

## 7. Emission schedule (why front-loaded)

| Phase | Emissions | Rationale |
|---|---|---|
| **Genesis** | heavy subsidy | pay early peers to bootstrap supply |
| **Growth** | tapering | hand off toward market rates |
| **Mature** | none | income = consumer fees only |

Emission rewards **supply creation**, not incumbency: once storage and query volume exist,
peers earn from *fees*, and no privileged emission keeps incumbents ahead.

## 8. Invariants

1. `Σ balances ≤ TOTAL_SUPPLY_MICRO` at all times.
2. No transfer/burn may make a balance negative
   ([tested](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-econ/src/ledger.rs)).
3. Every payout traces to at least one verified `Meter` event.
4. Self-consumption yields zero payout.

## 9. Open economic questions

Tracked in the backlog ([plans/07-backlog.md](../plans/07-backlog.md)):

- optimal storage vs. retrieval fee split,
- stake minimum calibration vs. Sybil cost,
- subsidy taper curve shape,
- whether query nodes charge a protocol-fixed or free-market margin.
