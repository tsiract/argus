# Cold Start: growing a 3-eye network into a 15-eye one

> *"maybe the project won't work if there are few in the network?"*

This is the single most important risk in any P2P design, and Argus answers it
structurally rather than pretending it away. A 15-member trustless committee **cannot
exist on day one** — there aren't 15 independent, staked, honest peers yet. So the
protocol runs in explicit, incentive-shaped **phases** whose parameters differ but whose
*soundness never regresses*.

## 1. The phases

From [`BootstrapPhase`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-core/src/config.rs):

| Phase | Committee `k` | Quorum | Trust posture | Emissions |
|---|---|---|---|---|
| **Genesis** | 3 | ⅔ of 3 (2 sigs) | seed validators privileged | heavy subsidy |
| **Growth** | 7 | ⅔ of 7 | quorum ramping | tapering |
| **Mature** | 15 | ⅔ of 15 | fully trustless | asymptotic tail (fees dominate) |

`k` only ever **grows** (`3 → 7 → 15`). Because the committee never shrinks, and quorum is
always ⅔ of the *current* size, **soundness does not regress** as the network matures.

## 2. Why a small `k` is still safe

With `k = 3`, safety holds while Byzantine weight `< ⅓`, i.e. **at most 1 traitor**. That
is a weak assumption — which is *exactly why it is temporary and explicitly privileged*.
Genesis validators are a small, known, accountable set (the seed set). Their privilege:

- is **disclosed**, not hidden,
- is **parameterised** (`committee_size` is config, not code),
- **expires** as real stake and peer count cross thresholds.

The alternative — launch at `k = 15` with 15 fake peers — is worse: it *looks* trustless
while being one operator wearing fifteen masks.

## 3. Transition triggers

Phase advances are triggered by **observable network state**, not by a date:

| From → To | Trigger (proposed) |
|---|---|
| Genesis → Growth | ≥ 7 independent staked peers, ≥ X OBOL total stake, Y epochs stable |
| Growth → Mature | ≥ 15 independent staked peers, ≥ X′ total stake, Y′ epochs stable |

Thresholds are governance parameters with hard floors encoded as constants
(`BOOTSTRAP_MIN_COMMITTEE_SIZE`, `REPUTATION_COMMITTEE_SIZE`).

## 4. Incentives during bootstrap

Cold start is a **supply problem**: nobody hosts because nobody queries, and vice versa.
The Genesis subsidy attacks the supply side directly — early hosters are **paid to exist**
before demand arrives. As demand appears, the subsidy **tapers**, and real consumer fees
take over.

Selection during Genesis still uses **stake-weighted sampling**
([`select_committee`](file:///Users/daisoncarino/Projects/p2p-search/crates/argus-reputation/src/select.rs))
over the small candidate set, so even in the privileged phase, membership is *not* a fixed
clique of the top-N.

## 5. What the user runs

```bash
# A genesis node today:
ARGUS_PHASE=genesis make dev

# Later, once the network is grown:
ARGUS_PHASE=mature make dev
```

`argus status` prints the effective committee size for the configured phase:

```
$ argus status
{ "phase": "Genesis", "committee_size": 3, "target_committee_size": 15, ... }
```

## 6. Failure & rollback

- If a phase transition proves premature (capture detected), governance can **hold** the
  current phase; the protocol does not force growth.
- Because all roots are committed, a *bad* epoch under a small committee is a detectable,
  forkable event — the cost of the weak phase is bounded and watchable.
- Phase is part of `NodeConfig`, so an operator can *pin* a conservative phase if it does
  not want to follow the ramp.

## 7. Summary

| Concern | Answer |
|---|---|
| "Too few peers" | run at `k = 3`, disclosed and temporary |
| "Fake decentralisation" | never launch at `k = 15` with fake peers |
| "Soundness regression" | committee only grows; quorum is relative to size |
| "Who pays early" | Genesis subsidy, front-loaded then tapered |
| "Who decides" | observable stake/peer thresholds, governance floored |
| "Can I opt out" | yes — pin `ARGUS_PHASE`, or run your own seed set |

## See also

Cold start is about *how few peers behave*. For *how a stranger finds and syncs with the
network at all* — genesis identity, seeds/DNS/DHT discovery, the initial snapshot download,
and how updates propagate — see [joining-and-sync.md](joining-and-sync.md).
