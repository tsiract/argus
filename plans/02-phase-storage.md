# Phase 02 — Storage & the `Proof-of-*` family

**Goal:** a hoster can durably store content, prove it persists, prove it made N distinct
replicas, and prove it served bytes — with a deterministic slash path for each lie.

**Status:** complete — capacity guard, CAS, erasure, the `Proof-of-*` family, the durable
on-disk store, and the adversarial test suite are all wired and tested.

## Deliverables

- `CapacityGuard` that **refuses** writes when full (`CapacityExceeded`).
- Hash-verified content-addressed store (`ContentStore`).
- Erasure coding (`10 + 4`) with shard hashes.
- Verifiers: `verify_retrieval`, `verify_storage_challenge`, `replica_tag`.
- A running PoSt challenge scheduler (epoch-driven).

## Tasks

- [x] `capacity.rs` — `admit(bytes) -> Result<()>`, `CapacityExceeded` on overflow.
- [x] `cas.rs` — `ContentStore` with hash-verified reads.
- [x] `erasure.rs` — `ErasureConfig {10,4}`, `encode`, `reconstruct`, `place`, `shard_hashes`.
- [x] `proofs.rs` — `verify_retrieval`, `verify_storage_challenge`, `replica_tag`.
- [x] **PoSt loop:** epoch tick → emit `Challenge` → collect `ChallengeResponse` →
      verify → emit `Meter::StorageProven` or schedule slash.
- [x] **PoRep sealing:** derive per-replica tags at store time; persist tag → root map.
- [x] **PoR settlement:** consumer confirmation path → `Meter::RetrievalServed`.
- [x] **On-disk layout:** replace in-memory `BTreeMap` CAS with a real store (file + index),
      with crash-safe writes and a manifest.
- [x] **Erasure integration:** systematic Reed–Solomon over GF(2⁸) — encode a blob into
      `10+4` shards, `place` them on distinct hosters, and `reconstruct` the blob from any
      `10` survivors (tested exhaustively over all loss patterns).
- [x] **Fuzz/adversarial tests:** deleted-block, partial-block, shared-tag, and stale-nonce
      attacks each caught as their own fault (PoSt modes + unit tests), plus an end-to-end
      simulation (`tests/adversarial.rs`) where one hoster that lies three ways is caught
      three times with no false positive on an honest hoster under simulated latency.

## Definition of done

An adversarial test where a hoster deletes a block, returns a wrong hash, and shares a
replica tag is **caught three times**, each producing a slashable fault
(`tests/adversarial.rs`), with no false positives on an honest hoster under simulated
latency. The fault is proven here; the stake penalty itself is executed by the epoch loop
in [Phase 05](05-phase-consensus-econ.md).

## Risks

| Risk | Mitigation |
|---|---|
| In-memory store hides real IO bugs | move to disk layout early (above) |
| Erasure placement coordination | start single-node, then spread shards |
| Challenge cost vs. value | tune sampling density; measure per-epoch cost |
| Replay/equivocation | nonce-bound challenges; per-query receipts |
