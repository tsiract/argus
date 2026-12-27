# Economics (OBOL)

Argus's token is **OBOL**, named for the coin the dead were given to pay the ferryman for
passage. Here it pays for the **passage of data**: storage kept, bytes served, pages
crawled, epochs validated.

## 1. Unit & supply

- `1 OBOL = 1_000_000 µOBOL` (micro-OBOL) — all internal accounting is integer µOBOL
  ([token.rs](../crates/argus-econ/src/token.rs)).
- **Fixed supply: 1,000,000,000 OBOL** (`TOTAL_SUPPLY_MICRO`).
- A genesis subsidy (`GENESIS_EPOCH_SUBSIDY_MICRO`) is released during Genesis, **halves**
  through Growth, and decays as an **asymptotic tail** through Mature — see §7.

Using integers (never floats) for balances removes a whole class of rounding/overflow
bugs; the [`Ledger`](../crates/argus-econ/src/ledger.rs)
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
([wire.rs](../crates/argus-core/src/wire.rs))
and is turned into a `Payout` by
[`MeterBook`](../crates/argus-econ/src/meter.rs).

## 3. Staking

To be *eligible* to answer or validate, a peer commits **stake**
([staking.rs](../crates/argus-econ/src/staking.rs)).
Stake does three jobs:

1. **Eligibility** — zero-stake peers are not selected.
2. **Selection weight** — larger stake ⇒ higher (but not guaranteed) committee chance.
3. **Collateral** — the thing that gets taken when you lie.

## 4. Slashing

A **provable fault** seizes stake
([`StakeTable::slash`](../crates/argus-econ/src/staking.rs)):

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

Rates live in [`Rates`](../crates/argus-econ/src/meter.rs)
so they can be tuned by governance within bounds without touching the accounting code. The
**settled v1 card** is [`V1_RATES`](../crates/argus-econ/src/meter.rs) — `1 µOBOL/byte/epoch`
for proven storage, `10 µOBOL/unit` for a served retrieval, and a flat `100 µOBOL` per accepted
crawl. Storage pays on *reach* (every stored byte, every epoch) while retrieval pays the higher
*rate* (a served byte, once); a consumer who wants one shard kept alive tops it up through the
prepay path (§6.1) rather than by retrieval alone.

### 6.1. Bootstrapping the economy (testnet)

Two funding paths make a fresh network liquid without a privileged mint:

- **Genesis allocation** ([genesis.rs](../crates/argus-econ/src/genesis.rs)) — epoch 0 mints
  `GENESIS_ALLOCATION_MICRO` (20% of supply) across five name-derived buckets
  (community / treasury / validators / faucet / founders). `GenesisAllocation::digest` gives a
  reproducible genesis-block hash; `argus genesis` prints the whole table as JSON.
- **Testnet faucet** ([faucet.rs](../crates/argus-econ/src/faucet.rs)) — `Faucet::new` refuses
  the mainnet id, so a drip can never fund a real deployment. A node claims
  `DEFAULT_DRIP_MICRO` at most once per `DEFAULT_CLAIM_COOLDOWN_EPOCHS`, bounded by the
  faucet bucket's reserve — the anti-abuse gate is the network id plus the cooldown.
- **Consumer prepay → storage subsidy** ([subsidy.rs](../crates/argus-econ/src/subsidy.rs)) —
  `PrepayBook::prepay` escrows a per-epoch budget for one shard, and each epoch `drip` splits
  it `STORAGE_SUBSIDY_BPS` / `PROTOCOL_FEE_BPS` (90 / 10) across the shard's holders. This is
  the "pay to keep *this* content alive" lever.

The end-to-end arc (faucet stake → register → first settlement) is proven by
[economy_bootstrap.rs](../crates/argus-node/tests/economy_bootstrap.rs).

## 7. Emission schedule (front-loaded, then a long tail)

Emission is **cap-bounded**: no epoch may push the running total past `TOTAL_SUPPLY_MICRO`.
The shape changes by [`BootstrapPhase`](../crates/argus-core/src/config.rs)
and is computed by
[`epoch_emission`](../crates/argus-econ/src/token.rs):

| Phase | Emission per epoch | Rationale |
|---|---|---|
| **Genesis** | flat `GENESIS_EPOCH_SUBSIDY_MICRO` | pay early peers to bootstrap supply |
| **Growth** | geometric halving every `HALVING_INTERVAL_EPOCHS` | hand off toward market rates |
| **Mature** | asymptotic tail: `remaining / MATURE_TAIL_DIVISOR` | decay toward the cap instead of a cliff — a ≥100-year horizon |

The schedule is **front-loaded** (a heavy subsidy while supply is bootstrapped) and
**asymptotic** (a decaying Mature tail rather than a hard stop). It rewards *supply
creation*, not incumbency: there is no privileged mint, and because the cap is fixed the
tail can only spend the *un-minted remainder* — it can never dilute holders past 1e9 OBOL.
At the proposed 600 s epoch the Mature tail is still paying out after 100 years (asserted in
the `token.rs` tests).

## 8. Invariants

1. `Σ balances ≤ TOTAL_SUPPLY_MICRO` at all times.
2. No transfer/burn may make a balance negative
   ([tested](../crates/argus-econ/src/ledger.rs)).
3. Every payout traces to at least one verified `Meter` event.
4. Self-consumption yields zero payout.

## 9. Open economic questions

Tracked in the backlog ([plans/07-backlog.md](../plans/07-backlog.md)):

- **storage vs. retrieval fee split — settled.** The v1 card is
  [`V1_RATES`](../crates/argus-econ/src/meter.rs) (`1 / 10 / 100 µOBOL`), frozen and pinned by
  the `frozen_params` test; re-tuning it is a governance act, not a runtime option.
- stake minimum calibration vs. Sybil cost,
- whether query nodes charge a protocol-fixed or free-market margin.
