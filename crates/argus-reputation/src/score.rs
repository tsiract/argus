//! Reputation scoring from observed signals.

use serde::{Deserialize, Serialize};

/// Rolling observations about a node, maintained by anyone who interacts with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStats {
    /// Fraction of challenges/queries answered on time, in `[0, 1]`.
    pub availability: f64,
    /// Fraction of retrievals whose bytes matched, in `[0, 1]`.
    pub retrieval_success: f64,
    /// Median response latency in milliseconds.
    pub latency_ms: u64,
    /// Count of *proven* faults (failed proofs, slashable events).
    pub proven_faults: u32,
}

/// Weights for the score components. All non-negative.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ScoreWeights {
    /// Weight on availability.
    pub availability: f64,
    /// Weight on retrieval success.
    pub retrieval: f64,
    /// Weight on low latency.
    pub latency: f64,
    /// Weight on stake (skin in the game).
    pub stake: f64,
    /// Penalty multiplier per proven fault.
    pub fault_penalty: f64,
}

impl Default for ScoreWeights {
    fn default() -> Self {
        Self {
            availability: 0.35,
            retrieval: 0.35,
            latency: 0.10,
            stake: 0.20,
            fault_penalty: 0.5,
        }
    }
}

/// Compute a reputation score in `[0, 1]`.
///
/// The score is intentionally a *soft* signal used only for selection weight;
/// correctness is still enforced by proof verification, so a wrong score cannot
/// by itself let a hoster lie.
#[must_use]
pub fn reputation_score(stats: &NodeStats, stake_normalized: f64, weights: &ScoreWeights) -> f64 {
    let latency_term = 1.0 / (1.0 + (stats.latency_ms as f64) / 1_000.0);
    let base = weights.availability * stats.availability.clamp(0.0, 1.0)
        + weights.retrieval * stats.retrieval_success.clamp(0.0, 1.0)
        + weights.latency * latency_term
        + weights.stake * stake_normalized.clamp(0.0, 1.0);

    // Proven faults decay the score multiplicatively and cannot be offset by
    // any amount of stake — misbehaviour is never worth it.
    let penalty = weights
        .fault_penalty
        .powi(stats.proven_faults.min(10) as i32);
    (base * penalty).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faults_dominate() {
        let w = ScoreWeights::default();
        let good = NodeStats {
            availability: 1.0,
            retrieval_success: 1.0,
            latency_ms: 10,
            proven_faults: 0,
        };
        let mut bad = good;
        bad.proven_faults = 5;
        assert!(reputation_score(&good, 1.0, &w) > reputation_score(&bad, 1.0, &w));
    }
}
