# Hosting & incentives — running a node, and why you'd want to

**Question this answers:** *how do we attract people to host, and what would we improve?*

## What a hoster does, and what it earns

A **hoster** stores content/index shards, answers retrievals, and answers storage challenges.
It is paid for exactly one thing: **proof that it did physical work** ([economics.md](economics.md)).

```mermaid
flowchart LR
    hoster["Hoster stores a shard"] --> post["answers PoSt challenge"] --> meter["Meter::StorageProven"]
    hoster --> por["serves a retrieval"] --> meter2["Meter::RetrievalServed"]
    meter --> pay["storage subsidy + consumer prepay"]
    meter2 --> pay2["retrieval fee"]
```

Two income streams: the **storage subsidy** (protocol emission for passing PoSt) and
**consumer prepay** (someone paying to keep content alive). Self-hosted `argus-api` earns
nothing by design — it is a personal indexer, not a network participant.

## What it costs

From [requirements.md](requirements.md):

| Role | CPU | RAM | Disk | Network |
|---|---|---|---|---|
| Query-only | 1 vCPU | 512 MB | ~250 MB + index | outbound HTTPS |
| **Hoster** | 2 vCPU | 2 GB | capacity + ~10% (default 64 GiB ⇒ ~72 GB) | inbound **UDP 4001** |
| Validator | 2 vCPU | 2 GB | tens of GB | stable, low-latency |

Disk is the binding constraint; a home connection and ordinary SSD are fine. Old laptops, a
NAS, or a Raspberry Pi can host — which is the point.

## Levers to attract hosters

- **Front-loaded subsidy.** Genesis emission is deliberately heavy early
  ([token.rs](../crates/argus-econ/src/token.rs)), so **being early pays the most**. That is
  the recruiting story — make it visible.
- **A low floor.** Docker is one command; query-only runs at 512 MB; hosters reuse hardware
  people already own.
- **Multi-instance per machine.** One operator can run *N* hosters with distinct
  `data_dir` / `listen` / `api_bind` / `key_path` / capacity ([config.rs](../crates/argus-core/src/config.rs)) —
  scale by allocating more disk, not more boxes.
- **Host the content you care about.** Consumer prepay → storage subsidy lets a user pay to
  *keep a specific site/index alive*, a far stickier reason to run a node than generic disk rental.
- **Trust as a feature.** A hoster can only lose stake on a **provably verified** fault
  ([staking.rs](../crates/argus-econ/src/staking.rs)) — honest operation cannot be silently
  confiscated.
- **Bootstrap incentives.** A testnet faucet and early-hoster rewards lower the cold-start cost
  of showing up at all.

## What we'd improve (operator-facing)

1. **Resource knobs.** Today only *disk* is configurable
   (`storage_capacity_bytes` / `storage_reserve_bytes`). Add `cpu_threads`,
   `max_concurrent_requests`, and a `gpu` toggle so "allocate more CPU/GPU" is real
   (there is no GPU compute in the tree yet).
2. **A multi-instance supervisor.** A small orchestrator to run and monitor *N* hosters on one
   machine, so "more usage" is a number, not *N* hand-written configs.
3. **An earnings & health view.** Uptime, PoSt pass rate, and slashes in one place — because
   "why should I host?" is answered by a transparent number, and there is no UI for the money today.
4. **One-command join.** A wizard that generates the key, stakes, and starts the node.
5. **(Network, prerequisite — now shipped)** Discovery is implemented: seed multiaddrs, DNS
   seeds, and DHT provider records (`ShardId → peers`) all ship in `argus-net`, behind the
   `libp2p` feature, alongside the QUIC transport ([diagrams.md §2](diagrams.md),
   [security.md §8](security.md)). The remaining network work is the daemon's per-request
   serving handlers and the public-testnet launch.

## The honest gate

**None of the earning path is live until the serving half ships.** The QUIC wire is real, but
every multi-machine claim above is designed and unit-proven, not yet run between independent
operators. The only fully-real, shippable product right now is the self-hosted `argus-api`
(personal search, no earning). Treat this page as the *plan* for hosting, and
[security.md](security.md) as the current state.
