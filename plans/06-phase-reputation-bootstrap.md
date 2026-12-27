# Phase 06 — Reputation & Bootstrap

**Goal:** committee selection is capture-resistant (stake-weighted sampling, not top-N),
reputation decays on faults, and the network ramps Genesis→Growth→Mature without a
soundness regression.

**Status:** primitives present; phase-transition logic and adversarial simulation pending.

## Deliverables

- `reputation_score` with multiplicative fault decay.
- `select_committee` via Efraimidis–Spirakis weighted reservoir sampling, seeded per epoch.
- Phase ramp: Genesis (k=3) → Growth (k=7) → Mature (k=15) driven by observable state.
- Adversarial simulation harness.

## Tasks

- [x] `score.rs` — `NodeStats`, `ScoreWeights`, `reputation_score`.
- [x] `select.rs` — `Candidate`, `select_committee` (weighted sampling, deterministic).
- [x] `config.rs` — `BootstrapPhase::committee_size` (3 / 7 / 15).
- [ ] **Seed derivation:** seed = previous epoch's `SnapshotCommit` hash (unpredictable
      pre-reveal, verifiable post-reveal).
- [ ] **Phase transitions:** thresholds on independent staked peers + total stake + stable
      epochs; hard floors from constants.
- [ ] **Privilege expiry:** Genesis seed privileges automatically lapse at Growth.
- [ ] **Sybil identity cost:** PoW ticket at registration + minimum stake to answer.
- [ ] **Adversarial sim:** N honest vs. M Byzantine; assert (a) capture probability below
      bound, (b) link-farm fails to move top result, (c) slashing nets out.
- [ ] Reputation persistence across epochs + decay tuning.

## Definition of done

The adversarial simulation shows: a Byzantine coalition below ⅓ never controls a commit; a
documented link-farm attack does not change the top result; and a simulated peer-count ramp
advances phases without a quorum-safety violation.

## Risks

| Risk | Mitigation |
|---|---|
| Sampling still capture-able with huge stake | diminishing returns / stake caps (backlog) |
| Phase transition gaming | require *independent* peers + stable epochs, not just count |
| Reputation collusion | faults are objective (proof-based), not voted |
| Determinism drift across nodes | fixed RNG + committed seed; cross-node test vectors |
