//! Logical time: epochs bind index snapshots, storage challenges, and payouts.

use serde::{Deserialize, Serialize};

/// Wall-clock length of one protocol epoch, in seconds — the commit window.
///
/// Frozen at `600 s` (`WHITEPAPER.md §15`): the interval after which state
/// (index snapshot, storage challenges, settlement) is committed. Wall time is
/// never the ordering source — [`Epoch`] is — but a fixed window sets emission
/// and challenge cadence.
pub const EPOCH_SECS: u64 = 600;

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
