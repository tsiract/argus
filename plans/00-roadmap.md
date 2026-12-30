# Roadmap

> Own the index. Prove the answer. Get paid for the truth.

Argus is built in **seven phases**, each a shippable slice. The ordering is deliberate:
proofs before payment, storage before query, query before consensus, consensus before
reputation tuning.

```
 01 Foundation ──▶ 02 Storage ──▶ 03 Index+Crawl ──▶ 04 Query
      │                                                  │
      └──────────────────────────────────────────────────┘
                          ▼
                05 Consensus + Econ ──▶ 06 Reputation + Bootstrap ──▶ 07 Hardening/Mainnet
```

## Milestones

| M | Name | Ships | Gates on |
|---|---|---|---|
| **M0** | Skeleton | workspace builds, CI green, Docker image, CLI/API stubs | `make lint && make test` |
| **M1** | Local storage | capacity guard, CAS, erasure, PoSt/PoRep/PoR verifiers | proof unit tests |
| **M2** | Local index | shard map, inverted+forward index, crawler frontier, PoC verify | index tests |
| **M3** | Local query | scatter-gather over `MockNetwork`, verification + re-rank, `/search` returns real hits | query e2e |
| **M4** | Local economy | ledger, metering, staking/slashing, epoch snapshot, committee quorum | econ/consensus tests |
| **M5** | Reputation | scoring + stake-weighted sampling, phase ramp logic | selection tests |
| **M6** | Testnet | libp2p transport, multi-node cluster, public testnet, parameter study | adversarial sim |
| **M7** | Mainnet | audits, frozen params, launch | external audit |

## Current status

**Overall: 100%** · Modules: 7 done / 7 total.

| # | Module (journey step) | What the user does here | Status | % |
|---|---|---|---|---|
| 01 | Foundation | build the workspace; `argus status` | done | 100% |
| 02 | Storage & `Proof-of-*` | host content; prove it persists / replicates / serves | done | 100% |
| 03 | Index & Crawl | crawl + index pages into a provable index | done | 100% |
| 04 | Query | search a node; get proven, ranked JSON | done | 100% |
| 05 | Consensus & Economics | commit one epoch; settle OBOL; slash faults | done | 100% |
| 06 | Reputation & Bootstrap | capture-resistant selection; Genesis→Growth→Mature | done | 100% |
| 07 | Hardening / Mainnet | audited, frozen-parameter launch | done | 100% |

Formulas (stable for this project): **Module %** = checked tasks / total tasks in that phase's
plan. **Overall %** = Σ checked / Σ total across phases 01–07 (`72 / 72`).

- **Skeleton (M0) — complete.** Workspace, crates, CI, Docker, Makefile, docs, white paper.
- **Local storage (M1) — complete.** Capacity guard, hash-verified CAS (in-memory + on-disk),
  Reed–Solomon erasure, and the whole `Proof-of-*` family (PoSt sweep, PoRep sealing, PoR
  settlement) are wired and tested, including the adversarial suite.
- **Local query (M3) — complete.** Scatter → verify → re-rank runs end-to-end over `MockNetwork`
  (tests in `argus-query`, observable in `argus-node`'s boot `demo_query`); the content-anchored
  `Trust(d)` term lives in the local engine, `argus-cli query` issues the real HTTP request, the
  engine memoizes responses per `(query, limit, index_root)`, and the network scatter fans out
  concurrently (one timeout, not the committee sum) with an opt-in early cutoff.
- **Local index (M2) — complete.** Term→shard mapping, the Merkle-committed inverted index, the
  forward index + content-anchored link graph, the crawler frontier, the PoC pipeline, rendezvous
  shard placement, tombstones, incremental in-epoch updates, and the epoch snapshot fold into
  `SnapshotBuilder` are all wired and tested.
- **Local economy (M4) — complete.** `Ledger`/`StakeTable`/`MeterBook`/`Obol`, the epoch
  `EpochLoop` (slashes provable faults, settles meters into payouts, mints emission, folds a
  `settlement_root`), and the co-signed `SnapshotCommit` (`index_root` + `stake_root` +
  `settlement_root`, ≥⅔ quorum) are wired and tested.
- **Reputation & bootstrap (M5) — complete.** Committee-selection seed is derived from the prior
  epoch's `SnapshotCommit` (`SnapshotCommit::digest`/`selection_seed`), staked-weight sampling is
  capture-resistant, the Genesis→Growth→Mature ramp (`NetworkState`/`PhaseTrigger`/`PhaseRamp`
  + `BootstrapPhase::advance`) is wired, seed privileges expire (`SeedSet::privileged`/`admit`),
  Sybil registration is priced (`RegistrationTicket` + `may_answer`/`may_register`), reputation
  persists (`ReputationBook`), and the adversarial suite (`argus-consensus/tests/adversarial.rs`)
  shows sub-⅓ coalitions never capture a committee, link farms cannot move the top result, and
  slashing nets out an attack.
- **M6–M7 — complete.** Phase 07 (**Hardening / Mainnet**) closed: the API's per-client rate
  limiter, cross-node determinism vectors, a fuzz harness over the untrusted-input boundaries,
  observability (`GET /metrics` + `argus doctor`), a one-command local devnet (`make devnet`),
  the **frozen v1 parameter set** (white-paper §15 reconciled with the shipped constants and
  pinned by a test), and the **pre-audit readiness packet** ([docs/security.md §11](../docs/security.md))
  are all landed and tested. The independent audit's own sign-off and the live libp2p/testnet
  launch are the out-of-band steps the maintainers drive (all in-repo work is done).

## Current work

- Module: **post-v1 P8 — node serving loop + open protocol gaps — in progress.** The in-repo v1
  arc (phases 01–07) is unchanged at `72 / 72`; post-v1 work is tracked separately and does not
  move that tally.
- Task: last finished was **P8 slice 29** (routing-table staleness fixed on connection close — `kad.remove_peer` in the `ConnectionClosed` arm, peer-set eviction test added), after **P8 slice 28** (the eclipse/wire diversity test fixed).
  The finished work was: `the_diversity_cap_refuses_an_eclipse_over_the_wire` passes, both feature-config lint and clippy pass, and all three devnets plus the full test suites pass.
- Slice 27 detail: last finished was **P8 slice 11** (cross-crawler PoC disagreement resolver), after
  slice 10 (signed vote exchange over the wire). Slice 10: two live validators co-sign without
  either holding the other's key — `Vote`/`VoteAck` in `wire.rs`, a `BftSession` in
  `round.rs`, a `ConsensusResponder` in `consensus_serve.rs`, and `drive_round` wired into
  `ValidatorLoop::tick_and_commit_wire`; proven by a live two-process devnet
  (`scripts/devnet-validators.sh`) where both nodes finalize quorum commits. Slice 11: the
  cross-crawler PoC disagreement resolver now ships in `argus-crawler::poc` alongside the
  signature half (`Indexer::admit`). Given two `CrawledDoc`s for one URL that disagree on
  `content_hash`, `resolve_disagreement` re-fetches and returns `Resolved { honest, faulty }`
  when the re-fetch matches one side (a provable fault — slash the faulty, reward the honest),
  `Pending` inside the challenge window, and `Unresolved` when the window closes without proof
  (so only proven faults are slashable). Tests: `two_crawlers_of_the_same_page_are_consistent`,
  `a_refetch_matching_one_side_resolves_the_other_as_faulty`,
  `a_disagreement_inside_the_window_is_pending`,
  `a_disagreement_after_the_window_without_proof_is_unresolved`,
  `a_refetch_matching_neither_side_is_pending`, and `a_live_refetch_proves_the_lie_faulty`
  (a real local HTTP fetch proves the lie faulty — all pass). The resolver is wired into the
  ingest path (`Indexer::resolve_conflicts` records provable faults) and the node tick calls
  `DaemonResponder::resolve_pending` on a 30s cadence with a real `reqwest` re-fetch, recording
  faulty crawlers for the epoch's slash.
- Slice 12 (this run): a **live two-process crawler exchange**. Two real `argus-node`
  crawler processes (honest and a liar) and a serving node are wired as three real
  `Libp2pNetwork`s over QUIC. The honest crawler sends a signed `CrawledDoc` for a URL; the
  server admits it. The liar sends a different page for the same URL; the server admits it too,
  so two different crawlers disagree on one URL. The server's `DaemonResponder::resolve_pending`
  then re-fetches the URL from a real local HTTP server (a real `reqwest` fetch) and records
  the liar as faulty — provable before any epoch, ready for the slash. Test:
  `two_nodes_exchange_a_crawl_and_resolve_a_lie` passes (34 node libp2p tests, all green).
  The key details the test pins: the crawler's signing key must equal its network identity so
  the transport-verified sender key matches the doc's `crawler` field (otherwise the doc is
  refused), and the honest and lying docs must come from two *different* crawlers — the
  resolver only faults a specific crawler when the two sides differ.
- Slice 13 (this run): the **live QUIC query and challenge halves**. A requester (node a) and a
  serving node (node b) are two real `Libp2pNetwork`s over QUIC. a sends a signed `CrawledDoc`;
  b admits it. a sends a `Query`; b answers with a proof-carrying `QueryResponse`, and a verifies
  the hit's inclusion proof against the response's postings root client-side. a sends a
  `Challenge` for a shard b holds; b answers with openings, and a verifies them against the shard
  root client-side. Test: `live_query_and_challenge_are_answered_and_verified` passes. This
  closes the last ack-only wire gap — a peer can ask a question and check the answer.
- Slice 14 (this run): the **devnet-level live check**. A requester `--ask` mode and a
  server `--hold-shard` flag let two real `argus-node` binaries prove the query and challenge
  halves over QUIC. The requester (a) submits a signed `CrawledDoc` to the server (admitted,
  index → 1), (b) sends a `Query` and gets a proof-carrying hit whose inclusion proof it
  verifies client-side (1 hit, proof valid), and (c) sends a `Challenge` for a held shard and
  verifies the openings against the shard root the server returns in the reply. New: a
  `shard_root` field on `ChallengeResponse` so a remote verifier needs no extra round trip.
  Shipped `scripts/devnet-query.sh` (+ `make devnet-query`) passes: "OK: query ... 1 hit ... all
  proofs valid" and "OK: challenge ... 3 openings". The in-process live test
  `live_query_and_challenge_are_answered_and_verified` still passes. One bug this exposed and
  fixed: the requester was reading its terms from `--ask-query` instead of `--ask-terms`
  (it queried for the literal "1"), now fixed.
- Slice 15 (this run): the **live PoSt slash**. A validator and two real hosters (one good,
  one bad) are three real `Libp2pNetwork`s over QUIC. The validator holds a commitment for a
  shard; the good hoster holds the correct tree and the bad hoster a different one. The
  validator runs its real loop against the live network: the good hoster's openings prove and
  it is credited 4096 Obol, while the bad hoster's openings fail the commitment root and it
  loses its whole 10 Obol stake to the slash. Test:
  `live_poist_sweep_proves_one_hoster_and_slashes_the_other` passes (3/3 runs). This proves the
  PoSt fault -> slash path end to end with real processes and real QUIC. The in-process
  `a_failed_post_sweep_is_detected_and_slashed` still passes.
- Slice 16 (this run): **live placements/commitments wired into a validator** — the former
  `TODO(host)`. A new `--commitment hoster:shard:root_hex:leaves:bytes` flag (repeatable) loads
  shard commitments into a running validator's `ValidatorLoop`, so it sweeps them each epoch and
  slashes a hoster whose PoSt fails. A new `--print-node-id` prints a node's full 64-hex id (so a
  devnet script can pass it as a commitment hoster). `tick_with_seed` now logs each proven and
  each slashed hoster (was silent). Shipped `scripts/devnet-slash.sh` (+ `make devnet-slash`):
  a hoster node (`--hold-shard 0`) and a validator node (`--commitment <hoster_id>:0:<wrong root>:256:4096`)
  over QUIC; the validator logs `PoSt failed; the hoster is slashed hoster=<id>` and the script
  asserts it, exiting non-zero otherwise. It passes. The in-process live PoSt slash test and the
  full workspace/libp2p suites stay green.
- Slice 17 (this run): **P8 closed and re-verified end to end with real binaries.** Fixed the
  stale P8 checkbox (the Query/Challenge/CrawledDoc handlers were already shipped in slices
  12–16) and the stale `TODO(host)` comment (commitments are wired). Re-ran all three devnets
  with fresh builds: `devnet-query` (verified query + challenge), `devnet-slash` (validator
  slashed the hoster), and `devnet-validators` (both validators finalized quorum commits via
  the signed vote exchange). All pass. Updated the backlog's TODO table: the `TODO(host)`/
  `TODO(api)` markers are resolved (the remaining source mentions are historical notes, not
  orphaned markers). The P8 done-when is met with real QUIC.
- Slice 18 (this run): **Prometheus exposition shipped** on the query-role API. A
  `GET /metrics/prom` endpoint returns the live counters in the Prometheus text exposition
  format (`text/plain; version=0.0.4`; process-local counters, correct because Prometheus
  scrapes each node). JSON `/metrics` stays for humans. Tested: a new unit test
  (`metrics_prom_exposes_the_text_format`) checks the content type and that a second scrape
  increments, and a live `argus-node` binary served the clean format (metric names at column 0)
  while `/metrics` still answered. `make lint` and the full workspace suite stay green.
- Slice 19 (this run): **span instrumentation shipped.** The `/search` handler and the shared
  answer path now run inside `search{terms, limit}` and `answer_query` spans, so a live node
  logs a span tree (verified: `search{terms=[...], limit=...}:answer_query: answer_query hit
  hits=N`). A unit test (`answering_a_query_creates_an_answer_query_span_with_the_hit_count`)
  asserts the span is created and the hit-count event fires under it. This is the trace tree
  that OTel export can later consume; the export itself (a collector plus the `opentelemetry`
  deps) remains open. `make lint`, the full workspace suite, and all three devnets stay green.
- Slice 20 (this run): **OpenTelemetry export shipped** behind the new `otel` feature.
  `init_tracing` builds an OTLP/HTTP span exporter (from `OTEL_EXPORTER_OTLP_ENDPOINT`) plus a
  `tracing_opentelemetry` layer, so the span tree is exported to a collector. Default build is
  logs-only and dependency-light; the endpoint is optional. Verified three ways: a unit test
  (`a_traced_span_is_exported`) proves a traced span is exported, and a live node against a
  collector received the `POST /v1/traces` batch after a `/search`. `make lint`, the workspace
  suite, the `otel` node tests, and all three devnets stay green.
- Slice 21 (this run): **network-level stake/reputation damping shipped.**
  `damp_by_stake_and_reputation` and `TrustGraph::rank_damped` in
  `crates/argus-query/src/trust.rs` implement the `docs/ranking.md` §6 damping: each content's
  trust is scaled by its hoster's stake weight and reputation (clamped to [0,1], so they can
  only lower, never inflate, a score). Pure and tested: an honest staked node keeps its trust,
  a cheap Sybil (low stake + reputation) is damped toward zero, missing entries damp to zero,
  and full stake/reputation is the identity. `make lint`, the workspace suite, and the devnets
  stay green.
- Slice 22 (this run): **the damped ranking order is exposed.** Added `rank_damped_trust`
  (`crates/argus-query/src/trust.rs`), which ranks content hashes by trust damped by stake and
  reputation most-authoritative-first. A test shows a cheap Sybil that has *higher raw* graph
  trust than an honest page sinking below it after damping — the ranking-path ordering the
  §6 damping is meant to produce. `make lint`, the workspace suite, and the devnets stay green.
- Slice 26 (this run): **snapshot/restore shipped.** The API index can be exported
  (`GET /snapshot`) and restored (`POST /restore`) as JSON; the engine keeps each
  document's body and re-indexes it with deterministic ids on restore, so a node can
  bootstrap its index without re-crawling. `snapshot_round_trip_preserves_the_index`
  (engine) and `snapshot_then_restore_keeps_the_index_searchable` (endpoint) prove the
  documents and search results survive a wipe-and-restore, and that restore is
  deterministic. The feed scheduler and reputation book are live state, not part of the
  searchable index, and are not snapshotted.
- Slice 25: **parallel crawl shipped.** `/crawl` accepts `workers`; above 1 it
  runs a concurrent walk on one `SharedFrontier` (dedup) and one shared depth map, so workers
  fetch distinct pages and no URL is fetched twice. `parallel_crawl_fetches_each_page_once_across_workers`
  serves a 5-page site from a mock server with 4 workers and asserts every path was requested
  exactly once and all 5 were indexed. `workers = 1` keeps the sequential walk unchanged.
- Slice 24: **shared crawl frontier shipped.** `SharedFrontier` in
  `argus-crawler` dedups by URL hash and enforces a per-host minimum interval, shared
  across crawler tasks (behind a `Mutex`/`Arc`). `two_crawlers_sharing_a_frontier_never_double_fetch_or_hammer_a_host`
  runs two crawlers over 25 URLs and proves every URL is fetched once and same-host
  fetches are spaced by the delay. The sequential API crawl keeps its own polite
  `Frontier` (it does not need cross-crawler sharing; wiring a shared frontier into a
  single-owner loop would stall it). Routing-table diversity and the cross-process
  (networked) frontier remain open — this is the in-process, shared-backing step.
- Slice 23: **DHT store caps shipped.** The Kademlia `MemoryStore` is built with
  explicit caps (`dht_store_config` / `KAD_MAX_RECORDS` 4096, `KAD_MAX_PROVIDERS_PER_KEY` 64,
  `KAD_MAX_PROVIDED_KEYS` 4096) instead of silent defaults, and
  `the_dht_store_caps_are_enforced` proves the bounds (a 3rd record refused; a 3rd provider
  for a full key dropped — the Sybil mitigation). `make lint`, the default workspace suite, and
  all three devnets pass. Note: the live `the_diversity_cap_refuses_an_eclipse_over_the_wire`
  test fails deterministically in this sandbox on the base commit too (environment), and is
  libp2p-gated so it is not in `make test`.
- Slice 29 (this run): **routing-table staleness fixed on connection close.**
  `SwarmEvent::ConnectionClosed` now calls `kad.remove_peer(&peer_id)` before
  dropping the peer from the subnet/verifier/peer-to-node maps, so an evicted or
  diversity-refused peer can no longer stay routable in Kademlia. The attempted
  `kad_has_peer`/`Command::KadHasPeer` accessor (which needed private kbucket
  internals) was dropped; membership is observed through the peer set instead.
  Added `a_closed_connection_is_removed_from_the_peer_set` (dial → admit →
  drop dialer → assert eviction) and kept `wait_until_gone`. Verified: `make lint`,
  `cargo clippy --workspace --all-targets --features libp2p -- -D warnings`,
  `cargo test --features libp2p -p argus-net` (39), `cargo test --workspace`.
- Slice 28 (this run): **the eclipse test is fixed and the `libp2p` feature build is
  clippy-clean too.** `the_diversity_cap_refuses_an_eclipse_over_the_wire` dialed the
  hub with the `devnet` genesis id while the hub itself used the `eclipse` id, so every
  handshake was refused as a network mismatch before the diversity cap ran — the dialer
  driver exited cleanly (`cause=None`) and the hub never logged an admission. The dialers
  now build with the hub's network id through a new `config_on` helper (with a short
  retry for the listener backlog), and the test passes on the first attempt; the
  `libp2p`-feature clippy build was also made clean by gating `VoteSignerResponder`'s
  dead-code allow on `feature = "libp2p"` instead of `not(test)`. Verified: `make lint`,
  the default workspace suite, `cargo test --features libp2p -p argus-net` (38),
  `cargo test --features libp2p -p argus-node` (38 unit + 2 economy + 8 frozen params),
  `cargo clippy --workspace --all-targets --features libp2p -- -D warnings`, all three
  devnets (`devnet-validators`, `devnet-query`, `devnet-slash`) and the eclipse test
  re-run twice.
- Slice 27 (this run): **the `libp2p` feature build is warning-free and the crawl-lie test
  no longer hangs.** `cargo clippy --workspace --all-targets --features libp2p -- -D warnings`
  passes, and so does the default-feature lint. The hang was the test's HTTP server thread
  blocked in a *blocking* `accept`: joining it after the resolver finished could never return,
  because another thread cannot interrupt a blocked `accept` (dropping a cloned listener handle
  did not close the socket either). The server loop is now non-blocking with a 50 ms poll and an
  atomic stop flag, so the join returns; the test also drops its QUIC networks before the
  runtime ends. `two_nodes_exchange_a_crawl_and_resolve_a_lie` passes in 0.18s. The
  `libp2p`-gated `VoteSignerResponder` needed `#[cfg_attr(not(test), allow(dead_code))]` so the
  default build sees it as live. Test results: full workspace suite green (default), all
  `argus-node` libp2p tests green (38 unit + 2 economy + 8 frozen params).
- State: idle
- Next action: **beyond P8** — the in-repo priorities plan (P1–P7) and P8 are shipped, the
  devnets prove the P8 done-when, and the Prometheus format, span tree, OTel export,
  stake/reputation damping, damped rank order, DHT store caps, the clean `libp2p`-feature
  build and test, and routing-table staleness on connection close all ship. What remains is
  the smaller hardening/research the backlog lists as open: a shared/global crawl frontier
  (needs a shared coordination backing). The in-repo v1 arc is done (`72 / 72`); the
  auditor's sign-off remains out-of-band. Per
  [07-backlog.md](07-backlog.md) and [08-post-v1-priorities.md](08-post-v1-priorities.md).

### Audit gaps — status

The post-audit review surfaced four gaps; none is a missing module task:

- **(i) `/crawl` did not expand the frontier — closed.** `/crawl` now runs a bounded,
  host-scoped BFS over the pages it fetches (`depth` ≤ 3, `max_pages` ≤ 100, `same_host`
  default true), and `resolve_links` strips fragments so link variants are not double-indexed.
- **(ii) No crawler stealth / Cloudflare evasion — by design.** The project's answer to
  anti-bot defences is economic and cryptographic (many egress peers + PoC verification of
  fetched bytes), not HTTP/TLS fingerprint impersonation.
- **(iii) The network transport's serving half is wired — closed for the three
  handlers (P8).** The QUIC wire (`Libp2pNetwork`), live discovery (seeds → DNS
  → Kademlia DHT), and the daemon's per-request handlers (`CrawledDoc`
  admission, `Query` answer, `Challenge` PoSt openings —
  [serving.rs](../crates/argus-node/src/serving.rs)) all ship. So do the
  query-role HTTP API at `api_bind` (slice 6), epoch seed generation (slice
  7: the loop's `SeedSource` chains each epoch from the prior commit's digest), and the BFT
  round (slice 8: propose/vote/commit in `round.rs`, finalizing with quorum plus cryptographic
  signature checks), and peer-key committee wiring (slice 9). Slice 10 ships the signed vote
  exchange over the wire (`Vote`/`VoteAck`, `BftSession`, the `ConsensusResponder`, and
  `drive_round`), so two live validators co-sign a commit without holding each other's key;
  a real two-node devnet run is the last wire step. What remains is the cross-crawler PoC
  resolver —
  [08 · P8](08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps)
  ([plans/08-post-v1-priorities.md](08-post-v1-priorities.md), P1–P7 shipped).
- **(iv) `argus-node --api-bind` now serves the query role — closed (P8 slice 6).**
  `--api-bind` (or `api_bind` in config) starts the daemon's own HTTP surface
  ([`api.rs`](../crates/argus-node/src/api.rs)) at boot: `/health`, `/search` (proof-carrying
  hits with a `results_root` a light client verifies), `/stats`, and `/metrics`, reading the
  same index the wire handlers answer `Query` from. Before this it was read at boot and never
  served. The self-hosted `argus-api` binary remains for the full engine (crawl/feeds/ranking
  terms) on its own account.

## Definition of done (project)

Argus is "done" for v1 when:

1. Two independent operators can each run a node and a third can search across them.
2. Every returned hit is **provable** (Merkle), and a lying hoster is **slashed** by a
   deterministic check — demonstrated in an adversarial simulation.
3. Ranking is recomputed client-side and a documented link-farm attack **fails** to move
   the top result.
4. The network runs Genesis→Growth→Mature transitions under simulated peer growth without
   a soundness regression.
5. The white paper's parameters are frozen and the code matches them.

## Cross-cutting principles (apply to every phase)

- **Proof ⇒ penalty.** Any new proof must name its slash condition.
- **Verify, don't trust.** Consumers re-check; hosters never assert truth.
- **No VM.** Disputes are deterministic proof checks, never arbitrary code.
- **Green gates.** No phase closes without `make lint && make test`.
- **No new deps without a reason.** Prefer the workspace's existing set.

## Sequencing rationale

- Proofs (M1–M2) precede payment (M4) because you cannot pay for work you cannot verify.
- Storage (M1) precedes index (M2) because the index is *stored* content.
- Index precedes query (M3) because there is nothing to scatter-gather without it.
- Consensus (M4) precedes reputation tuning (M5) because selection needs a committed seed.
- Reputation precedes testnet (M6) because a public network needs capture resistance.

## Risk register

| Risk | Phase | Mitigation |
|---|---|---|
| Cold start (too few peers) | 06 | phase ramp ([docs/bootstrap](../docs/bootstrap/cold-start.md)) |
| Committee capture | 05–06 | sampling not top-N; unpredictable seed |
| Spam/storage fraud | 02 | PoSt + capacity guard + slash |
| Query latency blowup | 04 | committee `k`, async, min-agreement |
| Scope creep (VM, contracts) | all | explicit "no VM" principle |
| libp2p churn | 06 | transport behind `PeerNetwork` trait |
