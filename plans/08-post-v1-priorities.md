# Post-v1 Priorities — ship the wire, then grow hosting

> Theme: the cryptography and the protocol are done; the **network** and the **reason to
> join** are next.

Phases 01–07 are complete (`72 / 72`) and every tracked task is checked
([00-roadmap.md](00-roadmap.md)). What remains is not "more protocol" — it is **connecting
real machines** and **making hosting worth someone's disk**. This plan takes the honest
priority order and the hoster-attraction picture and works them into ordered, shippable
slices.

This is a **post-v1** plan: it is deliberately separate from the 01–07 tally, so adding to it
does not move the `72 / 72` checkpoint. Each slice still ends green (`make lint && make test`).

## Goal

Two independent operators each run a node on their own hardware, a third searches across
them over a **real network**, and hosting is attractive enough that ordinary people bother.

## The priority order (worked out)

Ordered by leverage, not by ease — P1 gates everything, and each later slice assumes the
earlier ones exist.

```mermaid
flowchart LR
    P1["P1 · ship the wire"] --> P2["P2 · discovery"]
    P1 --> P3["P3 · resource knobs + multi-instance"]
    P1 --> P4["P4 · economy bootstrap"]
    P1 --> P5["P5 · light / mobile client"]
    P2 --> P4
    P2 --> P7["P7 · network hardening"]
    P3 --> P6["P6 · hoster observability"]
    P4 --> growth["Growth · attract hosters"]
    P6 --> growth
```

### P1 — Ship the wire (libp2p)

- **Why now:** the protocol is real; only the *wire* was mocked. Nothing multi-machine works
  until this lands — it is the single blocker behind every other item.
- **Deliverables:** a real `Libp2pNetwork` behind the existing `libp2p` feature, and its
  construction replacing `MockNetwork` in the daemon.
- **Tasks:**
  - [x] `argus-net` — implement `libp2p_transport` (QUIC transport + `request-response` +
    `gossipsub` + `identify`), mapping onto the four `PeerNetwork` methods
    (`dial` / `request` / `broadcast` / `peers`).
  - [x] `argus-net` — carry the existing [`Handshake`](../crates/argus-net/src/handshake.rs)
    on connect and gate on `network_id` via `DiscoveryService::verify_handshake`.
  - [x] `argus-node` — build the transport at boot (feature-gated); dial `seeds`; retire the
    `MockNetwork` boot path. *(Application response handlers — Query/Challenge/`CrawledDoc`
    — still ack-only; wiring their semantics is the follow-up, tracked by the node `TODO`s.)*
  - [x] `argus-cli` — `check_network` uses the real transport.
  - [x] `argus-node` / tests — demote `MockNetwork` to `#[cfg(test)]`; it stays the correct
    test double for `QueryRunner`, it just stops being production.
  - [x] `scripts/devnet.sh` — grow into a **two-process real-QUIC** test that asserts the two
    nodes exchange a `SnapshotCommit`.
- **Done when:** two `argus-node` processes on distinct ports exchange a co-signed
  `SnapshotCommit` over QUIC, and `make devnet` asserts it.
- **Risks:** libp2p 0.54 pulls ~20 new crates (QUIC/gossipsub/kad/identify) → heavier build;
  swarm API churn → keep it all behind the `PeerNetwork` trait so the rest never sees libp2p.

### P2 — Discovery: seeds → DNS → DHT

- **Why now:** seeds are a bootstrap convenience; the network self-sustains only once the DHT
  can answer "who holds shard 42?".
- **Deliverables:** a DNS-seed resolver and Kademlia **provider records** keyed by `ShardId`.
- **Tasks:**
  - [x] `argus-net` — Kademlia behaviour; publish/query provider records for shards (keyed by
    `ShardId`; a two-node test resolves a shard to its holder over the DHT).
  - [x] `argus-net` — DNS seed resolution feeding `GenesisSpec.seeds`/`dns_seeds`
    (`dial_targets` expands DNS seeds to `/dnsaddr/<name>`, resolved by libp2p's `dns`
    transport; seeds without a `/p2p/<peerid>` suffix now dial).
  - [x] `argus-net` — drive `PeerDirectory`/`DiscoveryService` from swarm events (identify feeds
    the DHT routing table; DHT `GetProviders` feeds `learn_provider`).
- **Done when:** a fresh node reaches peers with the hardcoded seed list unreachable (DNS +
  DHT only), and resolves a shard to its holders.
- **Risks:** eclipse attacks → P7; DHT sizing at scale → cap and diversity rules.

### P3 — Resource knobs + multi-instance

- **Why now:** a hoster can only size **disk** today. "Allocate more usage" must be real, and
  one operator should be able to run many hosters on one box.
- **Deliverables:** a `resources` config section and a supervisor for N instances.
- **Tasks:**
  - [x] `argus-core` — add `resources { cpu_threads, max_concurrent_requests, gpu }` to
    `NodeConfig` and wire it into the runtime / fetch loop (GPU is a **toggle only** — there
    is no GPU compute in the tree yet). `cpu_threads` pins the runtime worker pool;
    `max_concurrent_requests` gates in-flight request handling.
  - [x] `argus-node` — `supervise --config-dir <dir>` launches and monitors one child node per
    config file (optional restart, health reports, clean teardown).
  - [x] docs — a worked multi-instance example (distinct `data_dir` / `listen` / `api_bind` /
    `key_path` / capacity per instance) in [hosting.md](../docs/hosting.md).
- **Done when:** one machine runs two hosters with different CPU caps and capacities, both
  visible and healthy under the supervisor.
- **Risks:** over-provisioning/DoS → per-instance caps enforced, not advisory.

### P4 — Bootstrap the economy

- **Why now:** nobody hosts a network with no liquid testnet OBOL to stake, and the pricing
  model is still open.
- **Deliverables:** a testnet faucet, a genesis distribution, and a settled fee split.
- **Tasks:**
  - [ ] `argus-econ` — **testnet-only** faucet to stake early hosters/validators.
  - [ ] `argus` genesis — a genesis allocation (who holds what at epoch 0).
  - [ ] `argus-econ` — settle the **storage vs. retrieval** fee split and tune `Rates`
    (the open question in [economics.md](../docs/economics.md)).
  - [ ] `argus-storage`/`argus-econ` — the **consumer prepay → storage subsidy** path
    ("pay to keep this content alive").
- **Done when:** a fresh hoster can faucet stake, register, and receive a first settlement.
- **Risks:** faucet abuse → rate-limited, testnet-id-gated; pricing games → bounded by cap.

### P5 — Light / consumer client

- **Why now:** users are how the network grows; the local engine is tiny enough to embed.
- **Deliverables:** a light query path reachable from phones.
- **Tasks:**
  - [ ] shape A — app-facing HTTP client (works against `argus-api` today).
  - [ ] shape B/C — an FFI (Android/iOS) or WASM light client (no storage, verify-only).
  - [ ] design record — [docs/mobile.md](../docs/mobile.md); opportunistic-host mode is a
    **protocol change** (PoSt exemption), tracked separately.
- **Done when:** a phone searches the network and every hit is proof-verified client-side.
- **Risks:** background limits / carrier NAT → clients first, hosters second (see mobile.md).

### P6 — Hoster observability

- **Why now:** "why should I host?" is answered by a transparent earnings number.
- **Deliverables:** an earnings + health view.
- **Tasks:**
  - [ ] `argus-api` — `/rewards` (projected + settled) and an uptime / PoSt pass-rate / slash
    summary alongside the existing `/metrics`.
  - [ ] `argus-cli` — `argus hoster status` for the same numbers without a browser.
- **Done when:** an operator can see what they have earned and whether they are healthy.
- **Risks:** estimates that mislead → label projected vs settled explicitly.

### P7 — Network hardening

- **Why now:** a public network is an attacked network.
- **Tasks:**
  - [ ] `argus-net` — anti-eclipse: diverse bootstrapping, peer eviction, Kademlia hardening.
  - [ ] `argus-reputation` — tune registration-PoW difficulty so constrained devices can still
    register while farms stay priced out.
  - [ ] `argus-net` — connection/bandwidth limits at the transport (the API is already
    rate-limited; the wire is not).
- **Done when:** the adversarial suite (`argus-consensus/tests/adversarial.rs`) runs over the
  real wire and still fails closed.

## Attracting hosters (the growth plan)

The pitch is **reliable + low-effort + paid**, plus a reason beyond money. Each lever maps to
a concrete task above — growth is a *consequence* of shipping, not a separate track.

| Lever | Why it works | Lands in |
|---|---|---|
| **Front-loaded subsidy, surfaced** | early hosters earn the most; emissions are heaviest at Genesis | P4 + P6 (`/rewards`) |
| **Low floor** | query-only at 512 MB; hoster 2 vCPU / 2 GB + disk; Docker one-liner | already shipped ([requirements.md](../docs/requirements.md)) |
| **Multi-instance** | allocate more disk, not more boxes; one operator, many hosters | P3 |
| **Host the content you care about** | prepay keeps a *specific* site alive — stickier than disk rental | P4 |
| **Trust as a feature** | stake is only lost on a *provable* fault — honest ops can't be silently seized | already designed ([staking.rs](../crates/argus-econ/src/staking.rs)) |
| **Testnet incentives** | a faucet + early-hoster rewards lower the cost of showing up | P4 |

## Definition of done (this plan)

1. Two independent machines run hosters that **find each other with no hardcoded seeds** and
   settle a real epoch over QUIC. *(P1–P2)*
2. A hoster can size CPU and disk and run multiple instances on one box. *(P3)*
3. A new operator can faucet stake → register → earn, and **see the earnings**. *(P4, P6)*
4. A phone can search the network with client-side proof verification. *(P5)*

## Risks (register)

| Risk | Mitigation |
|---|---|
| libp2p churn / build weight | keep it behind `PeerNetwork`; feature-gated |
| No one hosts a liquid-free network | faucet + front-loaded subsidy (P4) |
| Mobile can't meet PoSt uptime | clients first; opportunistic host as a protocol change (P5) |
| Pricing games | cap-bounded emission + fee split settled in P4 |
| Scope creep into a VM / contracts | unchanged "no VM" principle ([00-roadmap.md](00-roadmap.md)) |
