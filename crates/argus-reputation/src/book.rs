//! Per-epoch reputation state: persistence, observation blending, and decay.
//!
//! [`crate::score::reputation_score`] is a pure function; something must hold
//! the observations it scores. That is the [`ReputationBook`]: a node's rolling
//! [`NodeStats`], updated as it is observed and **decayed each epoch** so a
//! hoster must keep earning its standing rather than resting on old work.
//!
//! Two ideas carry the "decay tuning":
//! - **Observation blend.** A new observation is mixed in with retention
//!   `decay`: `s ← decay·s + (1 − decay)·sample`. `decay` near 1 is a long
//!   memory; near 0 trusts only the latest sample.
//! - **Silence decay.** A node that is not observed for an epoch has its
//!   continuous signals multiplied by `decay` ([`ReputationBook::decay_all`]),
//!   so unobserved hosters drift downward and must reappear to recover.
//!
//! Proven faults are **not** decayed: they are objective, proof-derived events,
//! and forgetting them is not the book's call to make.
//!
//! The book is `serde`-serialisable so a node can persist it across restarts
//! and epochs without recomputing history.

use std::collections::BTreeMap;

use argus_core::ids::NodeId;
use serde::{Deserialize, Serialize};

use crate::score::{NodeStats, ScoreWeights, reputation_score};
use crate::select::Candidate;

/// The default per-epoch retention used by [`ReputationBook::default`].
pub const DEFAULT_DECAY: f64 = 0.9;

/// Rolling reputation state for a set of nodes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReputationBook {
    weights: ScoreWeights,
    decay: f64,
    #[serde(with = "stats_as_seq")]
    stats: BTreeMap<NodeId, NodeStats>,
}

/// Serde helper: a `BTreeMap<NodeId, NodeStats>` cannot be a JSON/TOML object
/// (keys must be strings), so persist it as a sequence of `(node, stats)` pairs.
mod stats_as_seq {
    use super::{BTreeMap, NodeId, NodeStats};
    use serde::Deserialize;
    use serde::ser::SerializeSeq;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<NodeId, NodeStats>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(map.len()))?;
        for (node, stats) in map {
            seq.serialize_element(&(node, stats))?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<NodeId, NodeStats>, D::Error> {
        let entries = Vec::<(NodeId, NodeStats)>::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

impl Default for ReputationBook {
    fn default() -> Self {
        Self::new(ScoreWeights::default(), DEFAULT_DECAY)
    }
}

impl ReputationBook {
    /// Create an empty book with the given weights and decay (`decay` is
    /// clamped to `[0, 1]`).
    #[must_use]
    pub fn new(weights: ScoreWeights, decay: f64) -> Self {
        Self {
            weights,
            decay: decay.clamp(0.0, 1.0),
            stats: BTreeMap::new(),
        }
    }

    /// The retention factor in effect.
    #[must_use]
    pub fn decay(&self) -> f64 {
        self.decay
    }

    /// The known node count.
    #[must_use]
    pub fn len(&self) -> usize {
        self.stats.len()
    }

    /// Whether no node is tracked yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stats.is_empty()
    }

    /// Every tracked node, in identity order.
    #[must_use]
    pub fn nodes(&self) -> Vec<NodeId> {
        self.stats.keys().copied().collect()
    }

    /// The raw stats for `node`, if any.
    #[must_use]
    pub fn stats(&self, node: &NodeId) -> Option<NodeStats> {
        self.stats.get(node).copied()
    }

    /// Blend a fresh observation into `node`'s stats (an exponential moving
    /// average with retention `decay`).
    ///
    /// A first observation *sets* the stats outright; later ones are blended.
    /// Continuous signals (availability, retrieval success, latency) are
    /// averaged; `proven_faults` **accumulates**, because a fault is a fact
    /// that must not be washed out by a good average.
    pub fn observe(&mut self, node: NodeId, sample: &NodeStats) {
        let keep = self.decay;
        let fresh = 1.0 - self.decay;
        match self.stats.get_mut(&node) {
            None => {
                self.stats.insert(node, *sample);
            }
            Some(entry) => {
                entry.availability =
                    (keep * entry.availability + fresh * sample.availability).clamp(0.0, 1.0);
                entry.retrieval_success = (keep * entry.retrieval_success
                    + fresh * sample.retrieval_success)
                    .clamp(0.0, 1.0);
                entry.latency_ms = blend_u64(entry.latency_ms, sample.latency_ms, keep, fresh);
                entry.proven_faults = entry.proven_faults.saturating_add(sample.proven_faults);
            }
        }
    }

    /// Record one **proven** fault against `node`.
    pub fn record_fault(&mut self, node: NodeId) {
        let entry = self.stats.entry(node).or_default();
        entry.proven_faults = entry.proven_faults.saturating_add(1);
    }

    /// Apply one epoch of silence decay to every tracked node.
    ///
    /// Continuous signals are multiplied by `decay`, so a hoster that stops
    /// being observed loses standing and must re-earn it. Faults persist.
    pub fn decay_all(&mut self) {
        for stats in self.stats.values_mut() {
            stats.availability *= self.decay;
            stats.retrieval_success *= self.decay;
        }
    }

    /// Score `node` at `stake_normalized`, or `0.0` if it is unknown.
    #[must_use]
    pub fn score(&self, node: &NodeId, stake_normalized: f64) -> f64 {
        self.stats.get(node).map_or(0.0, |s| {
            reputation_score(s, stake_normalized, &self.weights)
        })
    }

    /// Build selection candidates from `stakes` (node → stake), scoring each by
    /// its reputation. Stake is normalized against the largest stake, so a
    /// hoster's *relative* skin in the game feeds the score. Nodes without
    /// stake are dropped (they cannot answer).
    #[must_use]
    pub fn candidates(&self, stakes: &BTreeMap<NodeId, u64>) -> Vec<Candidate> {
        let max_stake = stakes.values().copied().max().unwrap_or(0);
        if max_stake == 0 {
            return Vec::new();
        }
        self.stats
            .keys()
            .filter_map(|node| {
                let stake = stakes.get(node).copied().unwrap_or(0);
                if stake == 0 {
                    return None;
                }
                let stake_normalized = stake as f64 / max_stake as f64;
                let score = self.score(node, stake_normalized);
                (score > 0.0).then_some(Candidate {
                    node: *node,
                    score,
                    stake,
                })
            })
            .collect()
    }
}

fn blend_u64(old: u64, sample: u64, keep: f64, fresh: f64) -> u64 {
    let blended = (keep * old as f64 + fresh * sample as f64).round();
    blended.max(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> NodeId {
        NodeId(argus_core::crypto::Hash([n; 32]))
    }

    fn good(latency: u64) -> NodeStats {
        NodeStats {
            availability: 1.0,
            retrieval_success: 1.0,
            latency_ms: latency,
            proven_faults: 0,
        }
    }

    #[test]
    fn a_first_observation_sets_the_stats() {
        let mut book = ReputationBook::default();
        book.observe(node(1), &good(10));
        let stats = book.stats(&node(1)).expect("tracked");
        assert_eq!(stats.availability, 1.0);
        assert_eq!(stats.latency_ms, 10);
    }

    #[test]
    fn a_fault_decays_the_score_and_persists() {
        let mut book = ReputationBook::default();
        book.observe(node(1), &good(10));
        let before = book.score(&node(1), 1.0);
        book.record_fault(node(1));
        let after = book.score(&node(1), 1.0);
        assert!(after < before, "a proven fault must lower the score");
        // A good average cannot erase the fault.
        book.observe(node(1), &good(10));
        assert!(book.score(&node(1), 1.0) <= after + f64::EPSILON);
        assert_eq!(book.stats(&node(1)).unwrap().proven_faults, 1);
    }

    #[test]
    fn silence_decays_a_node_toward_untrusted() {
        let mut book = ReputationBook::default();
        book.observe(node(1), &good(10));
        let fresh = book.score(&node(1), 1.0);
        for _ in 0..20 {
            book.decay_all();
        }
        let stale = book.score(&node(1), 1.0);
        assert!(stale < fresh, "an unobserved node must drift down");
    }

    #[test]
    fn a_good_observation_recovers_a_decayed_node() {
        let mut book = ReputationBook::new(ScoreWeights::default(), 0.5);
        book.observe(node(1), &good(10));
        for _ in 0..6 {
            book.decay_all();
        }
        let decayed = book.score(&node(1), 1.0);
        for _ in 0..6 {
            book.observe(node(1), &good(10));
        }
        assert!(
            book.score(&node(1), 1.0) > decayed,
            "renewed good behaviour must restore standing"
        );
    }

    #[test]
    fn the_book_round_trips_through_serde() {
        let mut book = ReputationBook::default();
        book.observe(node(1), &good(10));
        book.record_fault(node(2));
        let json = serde_json::to_string(&book).expect("serialize");
        let restored: ReputationBook = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.len(), 2);
        assert_eq!(restored.stats(&node(1)), book.stats(&node(1)));
        assert_eq!(restored.stats(&node(2)).unwrap().proven_faults, 1);
        assert_eq!(restored.score(&node(1), 1.0), book.score(&node(1), 1.0));
    }

    #[test]
    fn candidates_require_stake_and_score() {
        let mut book = ReputationBook::default();
        book.observe(node(1), &good(10));
        book.observe(node(2), &good(10));

        let mut stakes = BTreeMap::new();
        stakes.insert(node(1), 100u64);
        // node(2) has no stake → excluded; node(3) unknown → excluded.
        let candidates = book.candidates(&stakes);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].node, node(1));
    }
}
