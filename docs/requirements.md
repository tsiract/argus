# Requirements — what it takes to build and run Argus

Sizing guidance for running Argus, from a laptop to a staked hoster. Numbers
reflect the code as it stands today (defaults are read from
[`config.rs`](../crates/argus-core/src/config.rs) and the
[`Makefile`](../Makefile)); treat the *minimum* column as the floor at which the
process runs, and the *recommended* column as where it is comfortable.

> Argus is early: the storage/proof core, the crypto (Ed25519 + signed handshake),
> the economy (staking/slashing), and the **P2P transport** are real and tested — a
> real QUIC wire (`Libp2pNetwork`, behind the `libp2p` feature; see
> [security.md](security.md)). The daemon answers per-request `CrawledDoc` / `Query` / `Challenge`
> over the wire; the remaining P8 gaps are tracked as
> [08 · P8](../plans/08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps).
> The headroom below is for the intended workload, not just today's skeleton.

## At a glance

| Workload | CPU | RAM | Disk | Network |
|---|---|---|---|---|
| **Build from source** | 2 cores (4+) | 4 GB (8 GB) | ~5 GB free | — |
| **Portal / query-only** (`make serve`) | 1 vCPU | 512 MB (1 GB) | ~250 MB + index | outbound HTTPS (crawl) |
| **Hoster** (`--role hoster`) | 2 vCPU | 2 GB (4 GB) | ≥ storage capacity + ~10% | inbound **UDP 4001** |
| **Validator** (`--role validator`) | 2 vCPU | 2 GB | tens of GB | stable, low-latency |
| **Docker runtime** | as above | as above | image ≈ 160 MB + volume | as above |

Figures in parentheses are recommended.

## Measured footprint (this build)

The table above is *sizing guidance*; these are *measurements* taken from the
shipped image, so you can sanity-check the estimates. Measured with the
`argus-api` container — the binary that actually serves a query path (index,
ranking, rate limiter) — against a **203-document index** on a laptop. The wire
is no longer the blocker (the QUIC transport ships), but this is still the
**process + local-engine cost, not a network workload**.

| State | Resident RAM (RSS) | CPU |
|---|---|---|
| Idle, just started | **2.2 MiB** | ~0% |
| After indexing 200 docs | 2.8 MiB | — |
| Mid-burst (3,000 queries) | 5.4 MiB | **8.6%** (one core) |
| Settled after the burst | 10.9 MiB | — |
| cgroup peak over the run | **17.6 MiB** | — |

- **Startup to ready:** ~190–300 ms (median ~200 ms) from process start to the
  port accepting requests.
- **Search latency** (203-doc index): **p50 1.5 ms** cold, **0.79 ms** warm (a
  repeated query served from cache).
- **Threads:** 9 at idle (a tokio runtime); RSS stays flat across the run — no
  per-query creep.
- **The 512 MB floor in the table is ~30× the peak RSS here.** That floor is
  headroom for the *intended* P2P workload (gossip, DHT, many peer connections),
  not for the local engine, which is tiny today.

## Building from source

- **Toolchain.** Rust **stable**, edition 2024 (Rust **1.85+**). `rustup` picks
  up the pinned toolchain from [`rust-toolchain.toml`](../rust-toolchain.toml).
- **Disk ~5 GB.** The toolchain is ~1.5 GB; `target/` for this workspace grows to
  a few GB because the release profile uses **fat LTO + `codegen-units = 1`**
  (`Cargo.toml`), which trades build time and disk for a smaller, faster binary.
- **RAM 4 GB minimum.** Fat LTO links the whole workspace in one unit; on a
  1–2 GB box the link step can OOM. 8 GB makes it painless.
- The build is dependency-heavy (tokio, axum, reqwest/rustls, and libp2p behind
  the `libp2p` feature). First build is the slow one; incremental builds are fast.

```bash
make release        # or: cargo build --release --workspace
```

## Running a node

Roles are composable (`--role hoster,query,validator`). Size for the heaviest
role the node carries.

### Portal / query-only

A **portal** node answers queries and can host its own single-node index
(`make serve`) — no staking, no earning.

- **CPU** 1 vCPU, **RAM** 512 MB min / 1 GB recommended.
- **Disk** ~250 MB for the binaries + `web/` assets, plus room for the local
  index under `ARGUS_DATA_DIR` (default `./argus-data`).
- **Network** outbound HTTPS for crawling/feeds; no inbound port needed unless it
  also hosts.

### Hoster

A **hoster** stores content/index shards, answers retrievals, and answers PoSt
challenges.

- **Disk is the binding constraint.** The node stores up to
  `ARGUS_STORAGE_CAPACITY_BYTES` (default **64 GiB**) and refuses writes once free
  space falls below `storage_reserve_bytes` (default **1 GiB**). Provision at
  least capacity **+ reserve + ~10%** for the manifest, ledger, and logs:

  ```
  disk ≈ ARGUS_STORAGE_CAPACITY_BYTES + 1 GiB reserve + ~10%
  ```

  For the 64 GiB default that is ~72–75 GB. Use fast, durable local SSD — the
  on-disk store writes blobs temp → `fsync` → atomic rename, so latency shows up
  directly in store throughput.
- **CPU** 2 vCPU, **RAM** 2 GB min / 4 GB recommended (hashing + Merkle work).
- **Network** inbound **UDP 4001** reachable (QUIC P2P) so peers can dial it;
  egress bandwidth scales with served retrievals and the per-epoch PoSt sweep.
  A home connection works; a symmetric uplink is better.

### Validator

A **validator** votes on snapshots, slashing, and settlement.

- **CPU** 2 vCPU, **RAM** 2 GB, modest disk (state + keys).
- **Network** must be **stable and low-latency** — a validator that misses quorum
  is a liveness problem. Prefer a host with a fixed public address.

## Networking

| Port | Proto | Purpose |
|---|---|---|
| **4001** | UDP | P2P transport (QUIC) — peer dials, challenges, retrieval |
| **8080** | TCP | HTTP search API + self-hosted UI (query role) |

- The listen address defaults to `/ip4/0.0.0.0/udp/4001/quic-v1`; the API binds
  `127.0.0.1:8080` by default (`ARGUS_API_BIND`) — bind `0.0.0.0:8080` to expose
  it beyond the host. Today the API/UI is served by the `argus-api` binary.
- Only **8080** needs to be public if you serve consumers; **4001/udp** must be
  reachable if you host.

## Docker

The runtime image is ~**160 MB** (Debian slim + three stripped binaries + the
web assets). It runs as an unprivileged user (`argus`, uid 10001) and expects a
writable volume at **`/var/lib/argus`**:

```bash
make build     # build the image
make run       # run with UDP 4001 + TCP 8080 mapped and a data volume
```

Give the container the same CPU/RAM you would give a native node, plus the volume
sized for storage (see *Hoster* above). Under Compose (`make up`) the cluster uses
a named volume `argus-a-data`.
