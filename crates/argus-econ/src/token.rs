//! OBOL monetary type and supply constants.

use argus_core::config::BootstrapPhase;
use argus_core::time::Epoch;
use serde::{Deserialize, Serialize};

/// An amount of OBOL, held in **micro-OBOL** (1 OBOL = 1_000_000 micro).
///
/// Integer micro-units avoid floating-point drift in balances.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct Obol(pub i64);

/// Micro-units per whole OBOL.
pub const MICRO_PER_OBOL: i64 = 1_000_000;

/// Total supply, in micro-OBOL (1 billion OBOL).
pub const TOTAL_SUPPLY_MICRO: i64 = 1_000_000_000 * MICRO_PER_OBOL;

/// Genesis subsidy per epoch, in micro-OBOL, used to seed the network (see
/// `docs/bootstrap/cold-start.md`). Tapers as the phase advances.
pub const GENESIS_EPOCH_SUBSIDY_MICRO: i64 = 5_000 * MICRO_PER_OBOL;

/// Epochs between successive subsidy halvings once the network is past Genesis.
///
/// The Growth taper halves the epoch subsidy on this interval; issuance is
/// therefore front-loaded (heavy early) but asymptotic rather than a cliff.
pub const HALVING_INTERVAL_EPOCHS: u64 = 4_000_000;

/// Divisor applied to the un-minted remainder each Mature epoch — the long tail.
///
/// A Mature epoch mints `remaining / MATURE_TAIL_DIVISOR`, so issuance keeps
/// decaying toward (but never past) the cap instead of stopping dead. At the
/// proposed 600 s epoch this sustains emission well beyond 100 years.
pub const MATURE_TAIL_DIVISOR: i64 = 1_000_000;

/// The OBOL emitted for one epoch of `phase`, given the total `emitted` so far.
///
/// The shape differs by phase but one rule binds them all: **the cap is never
/// exceeded** — every result is clamped to the un-minted remainder
/// `TOTAL_SUPPLY_MICRO - emitted`, and an exhausted cap emits nothing.
///
/// - **Genesis** — a flat [`GENESIS_EPOCH_SUBSIDY_MICRO`]; heavy, to bootstrap supply.
/// - **Growth** — geometric halving every [`HALVING_INTERVAL_EPOCHS`]; the taper.
/// - **Mature** — an asymptotic tail, `remaining / MATURE_TAIL_DIVISOR` per epoch,
///   so emission decays toward the cap rather than ending — a ≥100-year horizon.
#[must_use]
pub fn epoch_emission(phase: BootstrapPhase, epoch: Epoch, emitted: Obol) -> Obol {
    let remaining = TOTAL_SUPPLY_MICRO.saturating_sub(emitted.0).max(0);
    let subsidy = match phase {
        BootstrapPhase::Genesis => GENESIS_EPOCH_SUBSIDY_MICRO,
        BootstrapPhase::Growth => {
            let halvings = u32::try_from(epoch.0 / HALVING_INTERVAL_EPOCHS).unwrap_or(u32::MAX);
            GENESIS_EPOCH_SUBSIDY_MICRO
                .checked_shr(halvings)
                .unwrap_or(0)
        }
        BootstrapPhase::Mature => remaining / MATURE_TAIL_DIVISOR,
    };
    Obol(subsidy.clamp(0, remaining))
}

impl Obol {
    /// Zero.
    pub const ZERO: Self = Self(0);

    /// Construct from whole OBOL.
    #[must_use]
    pub const fn from_obol(obol: i64) -> Self {
        Self(obol.saturating_mul(MICRO_PER_OBOL))
    }

    /// The whole-OBOL value, truncated.
    #[must_use]
    pub const fn whole(self) -> i64 {
        self.0 / MICRO_PER_OBOL
    }

    /// Checked addition.
    ///
    /// # Errors
    /// Returns `None` on overflow.
    #[must_use]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    /// Checked subtraction.
    ///
    /// # Errors
    /// Returns `None` on underflow.
    #[must_use]
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        self.0.checked_sub(other.0).map(Self)
    }
}

impl std::fmt::Display for Obol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} OBOL", self.whole())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The frozen epoch length comes from the protocol constants (WHITEPAPER §15)
    // rather than a local copy, so the emission horizon tracks the real window.
    use argus_core::time::EPOCH_SECS;
    const SECS_PER_YEAR: u64 = 365 * 24 * 60 * 60;
    const CENTURY_EPOCHS: u64 = 100 * SECS_PER_YEAR / EPOCH_SECS;

    #[test]
    fn genesis_emission_is_flat_and_heavy() {
        for epoch in [0u64, 1, 12_345, CENTURY_EPOCHS] {
            assert_eq!(
                epoch_emission(BootstrapPhase::Genesis, Epoch(epoch), Obol::ZERO),
                Obol(GENESIS_EPOCH_SUBSIDY_MICRO),
            );
        }
    }

    #[test]
    fn growth_subsidy_halves_each_interval() {
        let full = GENESIS_EPOCH_SUBSIDY_MICRO;
        let at = |epoch: u64| epoch_emission(BootstrapPhase::Growth, Epoch(epoch), Obol::ZERO).0;
        assert_eq!(at(0), full);
        assert_eq!(at(HALVING_INTERVAL_EPOCHS - 1), full);
        assert_eq!(at(HALVING_INTERVAL_EPOCHS), full / 2);
        assert_eq!(at(2 * HALVING_INTERVAL_EPOCHS), full / 4);
    }

    #[test]
    fn emission_never_exceeds_the_cap() {
        let near_cap = Obol(TOTAL_SUPPLY_MICRO - 1);
        let cases = [
            Obol::ZERO,
            Obol(TOTAL_SUPPLY_MICRO / 2),
            near_cap,
            Obol(TOTAL_SUPPLY_MICRO),
        ];
        for phase in [
            BootstrapPhase::Genesis,
            BootstrapPhase::Growth,
            BootstrapPhase::Mature,
        ] {
            for emitted in cases {
                for epoch in [
                    0u64,
                    1,
                    HALVING_INTERVAL_EPOCHS,
                    3 * HALVING_INTERVAL_EPOCHS,
                    u64::MAX,
                ] {
                    let e = epoch_emission(phase, Epoch(epoch), emitted);
                    assert!(e.0 >= 0, "emission must not be negative");
                    assert!(
                        emitted.0 + e.0 <= TOTAL_SUPPLY_MICRO,
                        "{phase:?} epoch {epoch} emitted {emitted:?} overflows the cap",
                    );
                }
            }
        }
    }

    #[test]
    fn an_exhausted_cap_emits_nothing() {
        let full = Obol(TOTAL_SUPPLY_MICRO);
        for phase in [
            BootstrapPhase::Genesis,
            BootstrapPhase::Growth,
            BootstrapPhase::Mature,
        ] {
            assert_eq!(epoch_emission(phase, Epoch(0), full), Obol::ZERO);
            // One micro short of the cap: at most that micro may be minted.
            let e = epoch_emission(phase, Epoch(0), Obol(TOTAL_SUPPLY_MICRO - 1));
            assert!(e.0 <= 1);
        }
    }

    #[test]
    fn mature_tail_still_emits_after_a_century() {
        let mut emitted = Obol::ZERO;
        for epoch in 0..CENTURY_EPOCHS {
            let e = epoch_emission(BootstrapPhase::Mature, Epoch(epoch), emitted);
            emitted = emitted.checked_add(e).unwrap();
        }
        assert!(emitted.0 <= TOTAL_SUPPLY_MICRO);
        let tail = epoch_emission(BootstrapPhase::Mature, Epoch(CENTURY_EPOCHS), emitted);
        assert!(tail.0 > 0, "Mature tail must still emit after 100 years");
    }
}
