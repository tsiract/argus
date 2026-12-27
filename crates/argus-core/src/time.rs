//! Logical time: epochs bind index snapshots, storage challenges, and payouts.

use serde::{Deserialize, Serialize};

/// A discrete protocol epoch.
///
/// All time-sensitive protocol events — index snapshot commits, PoSt
/// challenges, settlement of earned [`crate::wire::Meter`] receipts — are
/// anchored to an epoch rather than wall-clock time, so nodes that disagree on
/// clocks still agree on ordering.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct Epoch(pub u64);

impl Epoch {
    /// The genesis epoch.
    pub const GENESIS: Self = Self(0);

    /// Advance by `n` epochs.
    #[must_use]
    pub fn advance(self, n: u64) -> Self {
        Self(self.0.saturating_add(n))
    }

    /// Whether `self` is at or before `other`.
    #[must_use]
    pub fn is_at_or_before(self, other: Self) -> bool {
        self.0 <= other.0
    }
}

impl std::fmt::Display for Epoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "epoch:{}", self.0)
    }
}
