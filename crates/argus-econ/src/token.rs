//! OBOL monetary type and supply constants.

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
