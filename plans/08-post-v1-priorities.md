# Post-v1 Priorities — ship the wire, then grow hosting

> Theme: the cryptography and the protocol are done; the **network** and the **reason to
> join** are next.

Phases 01–07 are complete (`72 / 72`) and every tracked task is checked
([00-roadmap.md](00-roadmap.md)). **P1–P7 have since shipped**, and **P8 is in progress**
(commit-signature verification and the live validator loop landed first). What remains is mostly
**connecting real machines** and **making hosting worth someone's disk** — plus a smaller set
of protocol gaps the network surface exposes (P8). This plan takes the honest priority order
and the hoster-attraction picture and works them into ordered, shippable slices.

This is a **post-v1** plan: it is deliberately separate from the 01–07 tally, so adding to it
does not move the `72 / 72` checkpoint. Each slice still ends green (`make lint && make test`).
Deferred ideas and long-horizon research that are *not* on this critical path live in
[07-backlog.md](07-backlog.md).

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
    P1 --> P8["P8 · serving loop + protocol gaps"]
    P1 --> P5["P5 · light / mobile client"]
    P2 --> P4["P4 · economy bootstrap"]
    P2 --> P7["P7 · network hardening"]
    P3 --> P6["P6 · hoster observability"]
    P8 --> P6
    P8 --> P4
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
    — are still ack-only; wiring their semantics is [P8](#p8--node-serving-loop--open-protocol-gaps),
    tracked by the node `TODO(host)`/`TODO(api)` markers.)*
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
  - [x] `argus-econ` — **testnet-only** faucet to stake early hosters/validators
    ([faucet.rs](../crates/argus-econ/src/faucet.rs)): `Faucet::new` refuses `mainnet_id`,
    drips `DEFAULT_DRIP_MICRO`, and rate-limits each node to one drip per
    `DEFAULT_CLAIM_COOLDOWN_EPOCHS`.
  - [x] `argus` genesis — a genesis allocation (who holds what at epoch 0)
    ([genesis.rs](../crates/argus-econ/src/genesis.rs)): `GenesisAllocation::standard` mints
    `GENESIS_ALLOCATION_MICRO` across five name-derived buckets, and `argus genesis` prints it
    as JSON (`network`, `genesis_block` digest, per-bucket `account`/`amount_obol`).
  - [x] `argus-econ` — settle the **storage vs. retrieval** fee split and tune `Rates`
    ([meter.rs](../crates/argus-econ/src/meter.rs)): the frozen `V1_RATES` card
    (`1 / 10 / 100 µOBOL`) — the open question in [economics.md](../docs/economics.md) is
    now closed (§9).
  - [x] `argus-storage`/`argus-econ` — the **consumer prepay → storage subsidy** path
    ("pay to keep this content alive") ([subsidy.rs](../crates/argus-econ/src/subsidy.rs)):
    `PrepayBook::prepay` escrows a per-epoch budget and `drip` splits it 90/10
    (`STORAGE_SUBSIDY_BPS` / `PROTOCOL_FEE_BPS`) across a shard's holders.
- **Done when:** a fresh hoster can faucet stake, register, and receive a first settlement.
  *(proven end-to-end by [economy_bootstrap.rs](../crates/argus-node/tests/economy_bootstrap.rs);
  the funding side composes with the loop via `EpochLoop::ledger_mut`.)*
- **Risks:** faucet abuse → rate-limited, testnet-id-gated; pricing games → bounded by cap.

### P5 — Light / consumer client

- **Why now:** users are how the network grows; the local engine is tiny enough to embed.
- **Deliverables:** a light query path reachable from phones.
- **Tasks:**
  - [x] shape A — app-facing HTTP client (works against `argus-api` today):
    `argus-api`'s `/search` now returns **proof-carrying** hits (one `result_leaf` per hit,
    a `results_root` commitment, and a Merkle `proof` per result), and the verify-only core
    is [`argus-query::light`](../crates/argus-query/src/light.rs) (`result_leaf`,
    `results_root`, `verify_and_rank`).
  - [ ] shape B/C — an FFI (Android/iOS) or WASM light client (no storage, verify-only).
  - [x] design record — [docs/mobile.md](../docs/mobile.md); opportunistic-host mode is a
    **protocol change** (PoSt exemption), tracked separately.
- **Done when:** a phone searches the network and every hit is proof-verified client-side.
  *(the shape-A path proves this today: `argus query --verify` verifies each hit's inclusion
  proof and re-ranks locally — [`argus-cli`](../crates/argus-cli/src/main.rs); the server
  side is covered by `argus-api`'s `search_results_are_provable_by_a_light_client`, which also
  shows a tampered score being rejected.)*
- **Risks:** background limits / carrier NAT → clients first, hosters second (see mobile.md).

### P6 — Hoster observability

- **Why now:** "why should I host?" is answered by a transparent earnings number.
- **Deliverables:** an earnings + health view.
- **Tasks:**
  - [x] `argus-api` — `/rewards` (projected + settled) and an uptime / PoSt pass-rate / slash
    summary alongside the existing `/metrics`. The shared view lives in
    [`argus-econ::rewards`](../crates/argus-econ/src/rewards.rs) (`HosterRewards` /
    `HosterHealth` / `HosterReport`), so both surfaces report identical numbers.
  - [x] `argus-cli` — `argus hoster status` for the same numbers without a browser.
- **Done when:** an operator can see what they have earned and whether they are healthy.
- **Risks:** estimates that mislead → label projected vs settled explicitly. *(Addressed: the
  view keeps `projected` and `settled` separate end to end and the self-hosted surface states in
  a `note` that nothing is settled — a projection is never rendered as a balance.)*
- **Shipped:** `argus-api`'s `/rewards` (exempt from rate limiting with `/health`/`/metrics`) and
  `argus hoster status` both render [`argus_econ::rewards`](../crates/argus-econ/src/rewards.rs);
  proven by `argus-api`'s `rewards_reports_the_rate_card_and_zero_settlement_for_self_hosting`.

### P7 — Network hardening

- **Why now:** a public network is an attacked network.
- **Tasks:**
  - [x] `argus-net` — anti-eclipse: per-subnet admission cap, peer eviction, diverse bootstrapping
    (Kademlia already runs as a `Server`, its address book fed only from `identify` of connected
    peers, so no further button was needed).
  - [x] `argus-reputation` — tune registration-PoW difficulty so constrained devices can still
    register while farms stay priced out.
  - [x] `argus-net` — connection/bandwidth limits at the transport (the API is already
    rate-limited; the wire is not).
- **Done when:** the adversarial suite (`argus-consensus/tests/adversarial.rs`) runs over the
  real wire and still fails closed.
- **Shipped:**
  - **Anti-eclipse** — [`DiscoveryService`](../crates/argus-net/src/discovery.rs) gained a
    per-[`SubnetId`](../crates/argus-net/src/discovery.rs) admission cap (`admit` / `Admit`),
    peer **eviction** (`disconnect` frees both the global and per-subnet slots), and diverse
    bootstrap ordering ([seeds.rs](../crates/argus-net/src/seeds.rs) interleaves the direct and DNS
    seed layers). The transport derives a peer's subnet from its address (IPv4 `/24`, IPv6 `/48`),
    refuses one whose subnet is saturated, and drops the connection; proven over the **real QUIC
    wire** by `libp2p_transport::tests::the_diversity_cap_refuses_an_eclipse_over_the_wire`.
  - **PoW tuning** — [`ticket.rs`](../crates/argus-reputation/src/ticket.rs) pins a sustainable
    difficulty **band** (`MIN_TICKET_DIFFICULTY_BITS` 12 … `MAX_TICKET_DIFFICULTY_BITS` 24) with
    `clamp_difficulty` / `expected_work`: the floor keeps a constrained device's registration to
    ≈4k hashes, the ceiling prices a mass-identity farm at ≈16.7M hashes per identity.
  - **Transport limits** — the `libp2p` behaviour tree now carries a
    `connection_limits::Behaviour` (caps on established, per-peer, and pending connections), the
    wire's own DoS floor beneath the per-subnet rule. Per-request **bandwidth** metering remains
    future work (libp2p ships no first-class bandwidth limiter).

### P8 — Node serving loop + open protocol gaps

- **Why now:** P1 shipped the **wire**; what a peer can actually *ask* it is still ack-only.
  The daemon's per-request handlers and the core gaps they expose — [security.md §8](../docs/security.md)
  — are the difference between "two processes exchange a commit" and "a network you can query".
  They are the three `TODO`s in [`argus-node`](../crates/argus-node/src/main.rs) made real.
- **Deliverables:** live request handling in the daemon, and the consensus/crawler gaps that
  make its answers trustworthy.
- **Tasks:**
  - [ ] `argus-node` — **Query / Challenge / `CrawledDoc` handlers** (`TODO(host)`): answer a
    shard query with proof-carrying hits, challenge storage (PoSt), admit a signed `CrawledDoc`.
    **Shipped:** the `CrawledDoc` half ([`serving.rs`](../crates/argus-node/src/serving.rs)) —
    a signed doc is verified with the peer's recovered public key and admitted into the index;
    the `Query` half (an inbound `Query` is answered from the index with
    proof-carrying hits), and the `Challenge` half (an inbound `Challenge`
    for a held shard is answered with the challenged leaf values and their
    Merkle proofs; an unknown shard gets an empty frame).
  - [x] `argus-node` — the **live node loop** (`TODO(consensus)`): run the validator/epoch loop
    and the PoSt fault-detection sweep, so `EpochLoop::settle` is called from a running node
    ([security.md §8.2](../docs/security.md)).
    **Shipped:** a validating node runs a [`ValidatorLoop`](../crates/argus-node/src/validator.rs)
    on an epoch ticker — each epoch it sweeps every hoster it knows via [`PostLoop`](../crates/argus-storage/src/post.rs),
    credits the proven meters, turns each failed sweep into a [`Fault`](../crates/argus-consensus/src/epoch.rs),
    and calls `EpochLoop::settle`; the `validator` role arms it in `boot_network`. `PostOutcome::proven`
    now carries the hoster id so each meter is attributed to its earner. Proven by
    `validator::tests::a_failed_post_sweep_is_detected_and_slashed` (a deleter's whole stake is seized).
  - [x] `argus-node` — serve the **query-role API** (`TODO(api)`): the daemon's own HTTP surface
    at `api_bind` — `/health`, `/search` (proof-carrying hits verified client-side via
    `result_leaf`/`verify_and_rank`), `/stats`, `/metrics`, reading the same index the wire
    handlers answer `Query` from ([`api.rs`](../crates/argus-node/src/api.rs)). This is also the
    vehicle for **P6**'s `/rewards` and for [audit-gap (iv)](00-roadmap.md#audit-gaps--status).
    Today the full engine (crawl/feeds/ranking terms) lives in the separate [`argus-api`](../crates/argus-api)
    binary, which keeps that role.
  - [x] `argus-consensus` — **verify commit signature bytes** over the commit digest, not only the
    signer-ID quorum ([lib.rs](../crates/argus-consensus/src/lib.rs); [security.md §8.1](../docs/security.md)).
    **Shipped:** a new [`Verifier`](../crates/argus-core/src/crypto.rs) seam in `argus-core` (the
    verify-only counterpart of `Signer`) lets `Committee::verify_commit` check each co-signer's
    signature bytes over `SnapshotCommit::digest()` against a caller-supplied peer-key registry,
    rejecting a commit that names enough signer IDs but carries forged bytes; `EpochLoop` gained
    `propose` (the unsigned commit) and its `commit` now takes the verifiers.
  - [x] `argus-consensus` — **epoch seed generation**: an unpredictable committee/challenge seed
    ([security.md §8.3](../docs/security.md)). **Shipped:** the validator loop's
    [`SeedSource`](../crates/argus-node/src/validator.rs) derives each epoch's PoSt challenge seed
    from the **previous epoch's committed snapshot digest**
    (`SnapshotCommit::selection_seed`) — unpredictable pre-reveal, verifiable post-reveal, and
    not a function of the epoch number. Before the first commit it falls back to a per-node
    OS-entropy seed (still epoch-keyed); a real deployment carries the previous commit in state.
    `tick_and_commit` chains each settled epoch into its commit, so the next epoch's seed derives
    from it. Proven by `validator::tests::committing_an_epoch_chains_the_next_seed_from_its_digest`,
    `the_seed_for_an_epoch_is_not_a_function_of_the_epoch_alone`, and
    `the_fallback_seed_is_random_per_process`.
  - [x] `argus-consensus` — a **BFT round protocol** (propose/vote/commit) behind the existing
    quorum math ([security.md §8.4](../docs/security.md)). **Shipped:** `round.rs` adds a
    deterministic leader (`leader_for`), propose → collect votes → commit. Votes are checked
    against the commit digest and committee membership, and the commit finalizes only with
    quorum **and** cryptographic signature verification (`BftRound::commit`, delegating to
    `EpochLoop::commit`). A partial vote set does not finalize; a forged or non-committee vote
    is rejected. `ValidatorLoop::with_committee` drives it, and
    `validator::tests::the_loop_finalizes_a_quorum_commit_that_chains_the_next_seed` proves a
    quorum commit carries valid signatures and chains the next seed.
    **Live wiring:** `Libp2pNetwork::peer_verifier_snapshot` reports each handshaked
    peer's verified key, and `ValidatorLoop::with_peer_committee` /
    `retarget_committee` adopt a committee built from the keys the loop holds — a
    node that holds a quorum-able set (devnet driver or test) runs the round, a
    single-key node finalizes unsigned. **Shipped (slice 10):** wire types `Vote`/`VoteAck`,
    a `BftSession`, and a `ConsensusResponder` that validates each vote under the sender's
    verified peer key, applies it, and acks with quorum state and the finalized commit;
    `drive_round` drives one epoch over the wire (the leader asks each peer for its signed
    vote and finalizes with quorum), and `ValidatorLoop::tick_and_commit_wire` wires it into
    the epoch tick (falling back to the local path without quorum). Live test
    `the_leader_collects_a_wire_vote_and_finalizes` runs two real `Libp2pNetwork` nodes over
    QUIC and the leader finalizes a quorum commit that verifies. A real two-process devnet
    (`scripts/devnet-validators.sh`) runs two `argus-node` binaries and both finalize a quorum
    commit via the wire vote exchange (proven: both report finalized ticks).
  - [x] `argus-crawler` — the **cross-crawler PoC resolver**: the two-crawler disagreement /
    challenge window ([security.md §8.6](../docs/security.md)). **Shipped (slice 11):**
    [`resolve_disagreement`](../crates/argus-crawler/src/poc.rs) takes two `CrawledDoc`s for one
    URL, re-fetches, and returns `Resolved { honest, faulty }` (a provable fault — slash the
    faulty, reward the honest), `Pending` inside the challenge window, or `Unresolved` when the
    window closes without proof (so only proven faults are slashable). Tests pass, covering
    consistent pages, a re-fetch that proves one side faulty, pending inside the window,
    unresolved after the window, and a live local-HTTP re-fetch that proves a lie faulty
    (`a_live_refetch_proves_the_lie_faulty`). It is wired into the ingest path
    (`Indexer::resolve_conflicts`) and the node tick (`DaemonResponder::resolve_pending`, a real
    `reqwest` re-fetch, faulty crawlers recorded for the epoch slash). **Shipped (slice 12):**
    a live two-process crawler exchange — an honest crawler and a liar each send a signed
    `CrawledDoc` to a serving node over real QUIC; the server admits both, and its
    `DaemonResponder::resolve_pending` re-fetches the URL from a real HTTP server and records
    the liar as faulty. `two_nodes_exchange_a_crawl_and_resolve_a_lie` passes.
    **Shipped (slice 13):** the live QUIC `Query` and `Challenge` halves — a requester sends a
    signed doc, a `Query`, and a `Challenge` to a serving node over real QUIC; the server
    answers with proof-carrying hits and openings, and the requester verifies the inclusion
    proof and the storage challenge client-side. `live_query_and_challenge_are_answered_and_verified`
    passes. **Shipped (slice 14):** the devnet-level live check — `scripts/devnet-query.sh`
    (+ `make devnet-query`) runs a server node (`--hold-shard`) and a requester (`--ask-query`
    / `--ask-challenge` / `--submit-url`) as two real binaries over QUIC; the requester submits
    a doc, queries it (verifying the inclusion proof), and challenges a shard (verifying the
    openings against the shard root the reply carries). A `shard_root` field was added to
    `ChallengeResponse` so the verifier needs no extra round trip. Passes: 1 verified hit and
    3 verified openings.
    **Shipped (slice 15):** the live PoSt slash — a validator plus two real hosters (one good,
    one bad) over QUIC; the validator credits the good hoster and slashes the bad one's whole
    stake when its openings fail the commitment root.
    `live_poist_sweep_proves_one_hoster_and_slashes_the_other` passes (3/3).
    **Shipped (slice 16):** live placements/commitments wired into a validator — the former
    `TODO(host)`. A `--commitment hoster:shard:root_hex:leaves:bytes` flag loads commitments into
    a running validator (it sweeps and slashes each epoch), `--print-node-id` prints a node id for
    a devnet script, and `tick_with_seed` logs proven/slashed hosters. `scripts/devnet-slash.sh`
    (+ `make devnet-slash`) runs a hoster and a validator as two real binaries and asserts the
    validator slashes the hoster over QUIC; it passes. The P8 done-when is now reached.
- **Done when:** a peer over the wire issues a `Query` and gets proof-carrying hits, and a running
  node detects a PoSt fault and settles a slash — with the commit signatures cryptographically
  checked.
- **Risks:** the slice is broad → keep each handler independently shippable; land the small,
  high-value **commit-signature verification** first, then the loop, then the handlers.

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
3. A peer can **query a running node over the wire** and get proof-carrying hits, and that node
   detects a fault and settles a slash — with commit signatures cryptographically verified. *(P8)*
4. A new operator can faucet stake → register → earn, and **see the earnings**. *(P4, P6)*
5. A phone can search the network with client-side proof verification. *(P5)*

## Risks (register)

| Risk | Mitigation |
|---|---|
| libp2p churn / build weight | keep it behind `PeerNetwork`; feature-gated |
| No one hosts a liquid-free network | faucet + front-loaded subsidy (P4) |
| Mobile can't meet PoSt uptime | clients first; opportunistic host as a protocol change (P5) |
| Pricing games | cap-bounded emission + fee split settled in P4 |
| P8 grows into a BFT/transport rewrite | ship handlers + commit-sig verify first; keep each independent ([07-phase-hardening.md](07-phase-hardening.md)) |
| Scope creep into a VM / contracts | unchanged "no VM" principle ([00-roadmap.md](00-roadmap.md)) |
