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
  `data_dir` / `listen` / `api_bind` / `key_path` / capacity / `resources` caps — launch them all
  with `argus-node supervise --config-dir <dir>`
  ([config.rs](../crates/argus-core/src/config.rs), [below](#running-multiple-hosters-on-one-machine)) —
  scale by allocating more disk, not more boxes.
- **Host the content you care about.** Consumer prepay → storage subsidy lets a user pay to
  *keep a specific site/index alive*, a far stickier reason to run a node than generic disk rental.
- **Trust as a feature.** A hoster can only lose stake on a **provably verified** fault
  ([staking.rs](../crates/argus-econ/src/staking.rs)) — honest operation cannot be silently
  confiscated.
- **Bootstrap incentives.** A testnet faucet and early-hoster rewards lower the cold-start cost
  of showing up at all.

## What we'd improve (operator-facing)

1. **Resource knobs — shipped.** A `resources` section — `cpu_threads` / `max_concurrent_requests` /
   `gpu` — sizes each instance: `cpu_threads` pins the runtime worker pool and
   `max_concurrent_requests` bounds in-flight request handling, both **enforced** (not advisory);
   `gpu` is a toggle only until GPU compute lands ([config.rs](../crates/argus-core/src/config.rs)).
2. **A multi-instance supervisor — shipped.** `argus-node supervise --config-dir <dir>` launches
   and monitors one child node per config file, optionally restarting the ones that exit
   ([below](#running-multiple-hosters-on-one-machine)).
3. **An earnings & health view — shipped.** Uptime, PoSt pass rate, and slashes in one place —
   because "why should I host?" is answered by a transparent number. `argus-api`'s `GET /rewards`
   returns the hoster's **projected vs. settled** earnings and health, and `argus hoster status`
   prints the same view from a terminal. Both render the shared
   [`argus-econ::rewards`](../crates/argus-econ/src/rewards.rs) shape, which keeps the projection
   explicitly labelled — self-hosted nodes settle nothing, so their earnings read as zero by
   design. (Live metered figures arrive with the daemon's serving loop, P8.)
4. **One-command join.** A wizard that generates the key, stakes, and starts the node.
5. **(Network, prerequisite — now shipped)** Discovery is implemented: seed multiaddrs, DNS
   seeds, and DHT provider records (`ShardId → peers`) all ship in `argus-net`, behind the
   `libp2p` feature, alongside the QUIC transport ([diagrams.md §2](diagrams.md),
   [security.md §8](security.md)). The remaining network work is the daemon's per-request
   serving handlers and the public-testnet launch.

## Running multiple hosters on one machine

One operator can run *N* instances on one box, each with its own identity, disk, ports, and
resource caps. Write one config file per instance into a directory:

```toml
# instances/hoster-01.toml — a small, capped instance
roles = ["hoster"]
data_dir = "./instances/data-01"
listen = ["/ip4/0.0.0.0/udp/4001/quic-v1"]
api_bind = "127.0.0.1:8081"
key_path = "./instances/key-01"
storage_capacity_bytes = 1073741824   # 1 GiB

[resources]
cpu_threads = 1                       # pin this instance to one worker thread
max_concurrent_requests = 64          # enforce a 64-request ceiling
gpu = false
```

```toml
# instances/hoster-02.toml — a larger instance on the same box
roles = ["hoster"]
data_dir = "./instances/data-02"
listen = ["/ip4/0.0.0.0/udp/4002/quic-v1"]
api_bind = "127.0.0.1:8082"
key_path = "./instances/key-02"
storage_capacity_bytes = 2147483648   # 2 GiB

[resources]
cpu_threads = 2
max_concurrent_requests = 128
gpu = true
```

Then hand the directory to the supervisor, which launches one child node per config file and
reports their health on an interval:

```sh
cargo build -p argus-node --features libp2p
./target/debug/argus-node supervise --config-dir instances --restart
```

```
INFO supervisor starting instances=2 dir=instances restart=true
INFO instance started instance=hoster-01 config=instances/hoster-01.toml
INFO instance started instance=hoster-02 config=instances/hoster-02.toml
INFO supervisor health healthy=2 total=2
INFO instance up instance=hoster-01 restarts=0
INFO instance up instance=hoster-02 restarts=0
```

`--restart` brings an instance back if it exits; the supervisor tears every child down on Ctrl-C.
Each child reads **only its own** config, so `data_dir` / `listen` / `api_bind` / `key_path` /
capacity / `resources` are per-instance — distinct ports and key files are what keep instances
from colliding. On boot each instance logs its effective caps, e.g.
`resource limits cpu_threads=1 cpu_threads_pinned=true max_concurrent_requests=64 gpu=false`.

## The honest gate

**A hoster's earning path is not live end to end yet.** The QUIC wire is real, the daemon's
`validator` role runs the live epoch loop (PoSt sweep → settle), the daemon answers `Query`
and `Challenge` requests over the wire, and its own HTTP query-role API serves at `api_bind`
(`/search` returns proof-carrying hits a light client verifies) — but the hoster's placement
is not yet fed to the validator loop (though the loop now seeds each epoch from the prior
commit's digest rather than the epoch number), so every multi-machine claim above is designed
and unit-proven, not yet run between independent operators. The only fully-real, shippable product right now is the self-hosted `argus-api`
(personal search, no earning). Treat this page as the *plan* for hosting, and
[security.md](security.md) as the current state.
