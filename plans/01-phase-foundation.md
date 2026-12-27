# Phase 01 — Foundation

**Goal:** a workspace that builds, lints clean, tests green, containerizes, and defines the
shared types everything else depends on.

**Status:** complete — every task implemented and tested (`make lint && make test` green).

## Deliverables

- Cargo workspace (`resolver = "3"`, edition 2024, `rust-version = 1.85`).
- `argus-core` spine: `ids`, `crypto`, `merkle`, `wire`, `config`, `time`, `error`.
- CI (fmt + clippy `-D warnings` + test + docker build), Release (binaries + GHCR image).
- Dockerfile (multi-stage), `docker-compose.yml`, `.env.example`, `Makefile`.

## Tasks

- [x] Workspace manifest + shared deps + lints (`argus-*`).
- [x] `argus-core` id newtypes: `DocId`, `NodeId`, `ShardId`, `TermHash`.
- [x] BLAKE3 `Hash`, `Signer` trait, `MerkleProof`.
- [x] Single `MerkleTree` + `verify_inclusion`, shared by index and storage.
- [x] Wire types: `Query`, `Hit`, `QueryResponse`, `Receipt`, `Challenge`,
      `ChallengeResponse`, `LeafOpening`, `CrawledDoc`, `Meter`, `SnapshotCommit`.
- [x] `Role`, `BootstrapPhase`, `NodeConfig` (+ `effective_committee_size`, `has_role`).
- [x] `ArgusError` taxonomy.
- [x] `argus-net` `PeerNetwork` trait + `MockNetwork`; libp2p behind opt-in feature.
- [x] Binaries: `argus-node`, `argus-api`, `argus-cli` (stubs).
- [x] CI + Release workflows; Docker; Makefile.
- [x] Concrete Ed25519 identity behind the `Signer` seam — `Ed25519Signer`/`Ed25519Verifier`
      in `argus-net/src/signer.rs`, with `NodeId = BLAKE3(pubkey)` so identity is key-bound.
- [x] Config file loading (TOML/JSON) + env merge in `argus-node` — `NodeConfig::from_toml`/
      `from_json` layered under CLI flags and `ARGUS_*` env in `build_config`/`load_config`.
- [x] `#![deny(missing_docs)]` promotion — workspace lint raised from `warn` to `deny`.

## Definition of done

`make lint && make test` green; `docker build .` succeeds; `argus status` prints JSON.

## Risks

| Risk | Mitigation |
|---|---|
| Toolchain drift (edition 2024 / MSRV) | pin `rust-toolchain.toml`, CI on stable |
| Over-abstracting early | keep `argus-core` minimal; add when a second user appears |
| libp2p weight in default build | keep transport opt-in; default build stays lean |
