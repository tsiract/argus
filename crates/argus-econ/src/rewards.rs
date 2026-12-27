//! The hoster's earnings & health view.
//!
//! "Why should I host?" is answered by one transparent number, and the earning
//! path is not yet live end to end — so this view is explicit about the
//! difference between **projected** earnings (what proven work would command at
//! the frozen [`crate::meter::V1_RATES`]) and **settled** earnings (what has
//! actually been paid into the [`crate::Ledger`]).
//!
//! Nothing here moves money: it is a read-only report an operator — or a node's
//! HTTP surface — renders. The projection is labelled as such precisely because
//! an estimate that looked like a balance would mislead.

use serde::Serialize;

use crate::meter::{Payout, Rates};
use crate::token::Obol;

/// Uptime, storage-challenge, and slashing counters for one hoster.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct HosterHealth {
    /// Seconds the node has been serving.
    pub uptime_secs: u64,
    /// PoSt challenges issued to this hoster so far.
    pub challenges_issued: u64,
    /// PoSt challenges answered in time.
    pub challenges_passed: u64,
    /// Proven faults — i.e. slashing events.
    pub slashes: u32,
    /// Total OBOL seized by slashing.
    pub slashed: Obol,
}

impl HosterHealth {
    /// The PoSt pass rate in `[0, 1]`.
    ///
    /// A hoster that has not been challenged yet reads as `1.0`: nothing has
    /// been missed, so there is nothing to distrust (an empty ratio must not
    /// look like a failure).
    #[must_use]
    pub fn post_pass_rate(&self) -> f64 {
        if self.challenges_issued == 0 {
            1.0
        } else {
            (self.challenges_passed as f64 / self.challenges_issued as f64).clamp(0.0, 1.0)
        }
    }

    /// Whether the hoster has a clean record — no proven fault on file.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        self.slashes == 0
    }
}

/// Earnings broken down by what is certain and what is still an estimate.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct HosterRewards {
    /// Already settled into the ledger — money the hoster has.
    pub settled: Payout,
    /// Accrued this epoch but not yet settled (a [`crate::meter::MeterBook`] in
    /// flight). This is a projection, not a balance.
    pub projected: Payout,
}

impl HosterRewards {
    /// Total settled earnings.
    #[must_use]
    pub fn settled_total(&self) -> Obol {
        self.settled.total()
    }

    /// Total projected earnings.
    #[must_use]
    pub fn projected_total(&self) -> Obol {
        self.projected.total()
    }

    /// Settled plus projected — the hoster's whole picture for the moment.
    #[must_use]
    pub fn total(&self) -> Obol {
        self.settled_total()
            .checked_add(self.projected_total())
            .unwrap_or_else(|| self.settled_total())
    }
}

/// The operator's full view: what the node has earned, and whether it is healthy.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct HosterReport {
    /// The rate card the projection was priced against.
    pub rates: Rates,
    /// Projected vs. settled earnings.
    pub rewards: HosterRewards,
    /// Uptime / PoSt / slash health.
    pub health: HosterHealth,
}

impl HosterReport {
    /// Build a report priced against `rates`.
    #[must_use]
    pub fn new(rates: Rates, rewards: HosterRewards, health: HosterHealth) -> Self {
        Self {
            rates,
            rewards,
            health,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchallenged_hoster_reads_as_fully_available() {
        let health = HosterHealth::default();
        assert_eq!(health.post_pass_rate(), 1.0);
        assert!(health.is_healthy());
    }

    #[test]
    fn the_pass_rate_reflects_missed_challenges() {
        let health = HosterHealth {
            challenges_issued: 10,
            challenges_passed: 8,
            ..HosterHealth::default()
        };
        assert!((health.post_pass_rate() - 0.8).abs() < f64::EPSILON);
    }

    #[test]
    fn a_proven_fault_makes_a_hoster_unhealthy() {
        let health = HosterHealth {
            slashes: 1,
            slashed: Obol::from_obol(5),
            ..HosterHealth::default()
        };
        assert!(!health.is_healthy());
        assert_eq!(health.slashed, Obol::from_obol(5));
    }

    #[test]
    fn settled_and_projected_totals_are_summed_separately() {
        let rewards = HosterRewards {
            settled: Payout {
                storage: Obol(100),
                retrieval: Obol(10),
                crawl: Obol(1),
            },
            projected: Payout {
                storage: Obol(50),
                retrieval: Obol::ZERO,
                crawl: Obol::ZERO,
            },
        };
        assert_eq!(rewards.settled_total(), Obol(111));
        assert_eq!(rewards.projected_total(), Obol(50));
        assert_eq!(rewards.total(), Obol(161));
    }
}
