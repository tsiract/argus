# Argus on Mobile — clients, light nodes, and what a phone can't do

**Question this answers:** *can Argus run on modern phones, or is it computers-only?*

## Short answer

Both — but the honest ranking is **phone-as-client first, phone-as-hoster second, phone-as-validator never.**
The **shape-A path now ships**: `argus-api`'s `/search` returns proof-carrying results and
`argus query --verify` verifies every hit client-side before trusting it (the verify-only core
is [`argus-query::light`](../crates/argus-query/src/light.rs) — no storage, no hosting). What
is **not** yet in the tree is a native Android/iOS or WASM target (shapes B/C) and mobile
hosting. This document records both the shipped client and the *design intent* that shapes the
rest.

## Why the engine already fits in a phone

The local engine is tiny. Measured ([requirements.md](requirements.md)):

| Metric | Value |
|---|---|
| Resident memory, idle | ~2.2 MiB |
| Resident memory after indexing 200 docs | ~2.8 MiB |
| Search latency (203-doc index) | p50 1.5 ms cold / 0.79 ms warm |

The 512 MB "floor" in the sizing table is headroom for the **network** workload (gossip, DHT,
many peers), not the engine. A query client — index, rank, verify — is cheap enough to embed.

## Three deployment shapes

```mermaid
flowchart TD
    app["Shape A — App talks to a portal over HTTPS<br/>no keys, no storage, zero node cost"]
    lib["Shape B — Embedded Rust core via FFI<br/>Android .so / iOS staticlib; app owns the node"]
    wasm["Shape C — WASM light client in a browser tab<br/>no install; query + verify only"]
```

| Shape | Moves data over | Keys / storage | Effort |
|---|---|---|---|
| **A · Portal client** | the portal's HTTP API (port 8080) | none | lowest |
| **B · Embedded lib** | P2P directly (QUIC) | full identity | highest |
| **C · WASM** | a portal or a browser-p2p bridge | none or ephemeral | medium |

Shape A is the simplest and is available *today* (the `argus-api` HTTP surface); B and C need
compilation targets and a light-client mode that does not exist yet.

## Role feasibility

| Role | On a phone? | Why |
|---|---|---|
| **Query / consumer** | **Yes — the win** | Tiny engine; low CPU; no uptime obligation. This is the biggest user surface. |
| **Opportunistic hoster** | **Partial** | PoSt challenges are random *per epoch*; a phone that is asleep or off Wi-Fi misses them → slash. Workable only as best-effort (below). |
| **Validator** | **No** | Needs stable, low-latency, fixed-address connectivity ([requirements.md](requirements.md)). Keep on servers. |

## The real blockers (technical, not hand-waving)

- **PoSt timing.** A hoster must be online at a *random* moment each epoch to answer a storage
  challenge. iOS and Android kill background sockets (Doze/App Nap), so a phone cannot promise
  that — and a missed challenge is a slashing event in the current design.
- **Inbound reachability.** Peers dial a hoster on **UDP 4001**. Carrier-grade NAT on mobile
  networks usually makes a phone undialable, so it can be a client but not reliably a server.
- **Cost.** Hashing + serving over a metered cellular link is bad for the user's bill.

## Recommended design

1. **Phones are clients first.** Ship Shape A (or B/C) so search on mobile is great — that is
   how the network gets *users*.
2. **Opportunistic hoster mode.** Host only while **charging AND on Wi-Fi**, capacity-capped.
   Crucially, this mode must be **exempt from PoSt slashing** (treat it as best-effort storage);
   that is a protocol decision, not a patch. Without the exemption, mobile hosting is a trap.
3. **Keep validators on servers.** Fixed address, stable link, always on.

## Status

| Capability | State |
|---|---|
| Query client on mobile | **Shape A ships** — `argus-api`'s `/search` returns proof-carrying hits and `argus query --verify` verifies + re-ranks every hit client-side (core: [`argus-query::light`](../crates/argus-query/src/light.rs)). No native FFI/WASM target (shapes B/C) yet |
| Opportunistic hoster | **Not built** — needs the PoSt exemption above |
| Validator on mobile | **Not intended** |
| P2P transport (any device) | **Shipped** — the real QUIC wire (`Libp2pNetwork`) + discovery are in the daemon; the mobile *client* (shape A/B/C) is [08 · P5](../plans/08-post-v1-priorities.md#p5--light--consumer-client) |

See also: [requirements.md](requirements.md) for the per-role sizing, [hosting.md](hosting.md)
for the hoster incentive picture, and [security.md §7](security.md) for the honest posture.
