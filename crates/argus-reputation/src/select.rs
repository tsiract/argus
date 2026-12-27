//! Stake-weighted committee selection.

use argus_core::ids::NodeId;

/// A selectable hoster: identity, reputation score, and stake.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    /// The hoster.
    pub node: NodeId,
    /// Reputation score in `[0, 1]`.
    pub score: f64,
    /// Staked weight (micro-OBOL).
    pub stake: u64,
}

/// Deterministically select up to `size` distinct candidates, weighted by
/// `score * stake`, seeded by `seed` (e.g. the query nonce).
///
/// Uses the Efraimidis–Spirakis weighted-reservoir trick: give each candidate a
/// key `u^(1/w)` and take the largest `size`, where `u` is uniform in `(0,1]`.
/// This is unbiased (fair to all weights), single-pass, and reproducible from a
/// seed — so every querier selects the *same* committee for the same query, yet
/// no one can predict future committees.
#[must_use]
pub fn select_committee(candidates: &[Candidate], size: usize, seed: u64) -> Vec<NodeId> {
    if size == 0 || candidates.is_empty() {
        return Vec::new();
    }

    let mut keyed: Vec<(f64, NodeId)> = candidates
        .iter()
        .filter(|c| c.stake > 0 && c.score > 0.0)
        .map(|c| {
            let weight = (c.score.max(f64::EPSILON)) * (c.stake as f64);
            let u = uniform_from_seed(seed, c.node);
            // u^(1/w); weight ties broken by the hash itself, which is stable.
            let key = u.powf(1.0 / weight.max(f64::MIN_POSITIVE));
            (key, c.node)
        })
        .collect();

    keyed.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    keyed.into_iter().take(size).map(|(_, node)| node).collect()
}

/// Map `(seed, node)` to a uniform value in `(0, 1]`.
fn uniform_from_seed(seed: u64, node: NodeId) -> f64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&seed.to_le_bytes());
    hasher.update(&node.0.0);
    let bytes = hasher.finalize();
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes.as_bytes()[..8]);
    // (x + 1) / (2^64 + 1) keeps the value strictly inside (0, 1].
    (u64::from_le_bytes(buf) as f64 + 1.0) / (u64::MAX as f64 + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::crypto::Hash;

    fn cand(n: u8, score: f64, stake: u64) -> Candidate {
        Candidate {
            node: NodeId(Hash([n; 32])),
            score,
            stake,
        }
    }

    #[test]
    fn selection_is_deterministic_and_bounded() {
        let pool = vec![
            cand(1, 0.9, 100),
            cand(2, 0.5, 100),
            cand(3, 0.7, 100),
            cand(4, 0.2, 100),
        ];
        let a = select_committee(&pool, 2, 42);
        let b = select_committee(&pool, 2, 42);
        assert_eq!(a, b);
        assert_eq!(a.len(), 2);
        assert_eq!(a.iter().collect::<std::collections::HashSet<_>>().len(), 2);
    }

    #[test]
    fn zero_stake_is_never_selected() {
        let pool = vec![cand(1, 1.0, 0), cand(2, 0.1, 10)];
        let picked = select_committee(&pool, 2, 7);
        assert!(picked.contains(&NodeId(Hash([2; 32]))));
        assert!(!picked.contains(&NodeId(Hash([1; 32]))));
    }
}
