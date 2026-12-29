//! Content-anchored trust: a damped authority score over the link graph.
//!
//! `docs/ranking.md` §5 explains the anti-manipulation idea: Argus anchors
//! authority in **content**, not URLs. An edge is `content_hash → content_hash`,
//! so to add one you must host the target's actual bytes (content-addressed and
//! PoSt-proven every epoch) — a recurring, slashable cost rather than a free
//! hyperlink.
//!
//! This module is the *base* function: a damped authority propagation over that
//! graph, and nothing else. It is a **pure function of the committed graph
//! data** — the same edges always yield the same scores — which is what lets a
//! consumer recompute it and treat a hoster's ordering as irrelevant (the
//! project's "Trust term coupling" risk mitigation). `damp_by_stake_and_reputation`
//! below applies the network-level damping by hoster **stake weight** and
//! **reputation** (`docs/ranking.md` §5) on top of this graph-only core.
//!
//! The score is a PageRank-style iteration with a teleport term, then
//! **min–max normalized** to `[0, 1]` so it drops straight into
//! [`combined_score`](crate::combined_score)'s `trust` argument:
//!
//! ```text
//! T(x) = (1 − d) + d · Σ_{s → x} T(s) / outdeg(s)     (d = damping)
//! trust(x) = (T(x) − min T) / (max T − min T)
//! ```
//!
//! Two properties fall out of the shape, both deliberate:
//! - a page nobody links to has no authority (`0.0`), rather than a free
//!   baseline; and
//! - a mutual-link cycle (`A ↔ B`) propagates no *net* authority — a two-page
//!   link farm cancels to zero — because the min–max spread collapses.

use std::collections::{BTreeMap, BTreeSet};

use argus_core::crypto::Hash;

/// Tuning knobs for the authority iteration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrustConfig {
    /// Damping factor `d` — the probability of following an edge. `0.85` is the
    /// classic PageRank value.
    pub damping: f32,
    /// Iterations to run. The small graphs a node keeps converge well within
    /// this; extra iterations are wasted work, not extra authority.
    pub iterations: u32,
}

impl Default for TrustConfig {
    fn default() -> Self {
        Self {
            damping: 0.85,
            iterations: 24,
        }
    }
}

/// The content-anchored link graph: source `content_hash → {target content_hash}`.
///
/// Edges point at target **content hashes**, not URLs. In the local engine the
/// caller resolves a page's outbound URLs to the content hashes of the documents
/// it has actually indexed; a link to something not held contributes no edge,
/// because there is no content to anchor it to.
#[derive(Clone, Debug, Default)]
pub struct TrustGraph {
    /// Source content hash → its distinct outbound target content hashes.
    outbound: BTreeMap<Hash, BTreeSet<Hash>>,
}

impl TrustGraph {
    /// Create an empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one document's outbound edges.
    ///
    /// Targets are de-duplicated and self-edges are dropped, so a single
    /// document cannot multiply its own vote. Re-adding the same source
    /// replaces its edges rather than compounding them.
    pub fn add_document(&mut self, source: Hash, links: &[Hash]) {
        let targets: BTreeSet<Hash> = links.iter().copied().filter(|t| *t != source).collect();
        if targets.is_empty() {
            self.outbound.remove(&source);
        } else {
            self.outbound.insert(source, targets);
        }
    }

    /// Documents with at least one outbound edge.
    #[must_use]
    pub fn len(&self) -> usize {
        self.outbound.len()
    }

    /// Whether the graph holds no edges.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.outbound.is_empty()
    }

    /// Compute damped authority for every node, normalized to `[0, 1]`.
    #[must_use]
    pub fn rank(&self, config: &TrustConfig) -> TrustScores {
        let mut nodes: BTreeSet<Hash> = BTreeSet::new();
        for (source, targets) in &self.outbound {
            nodes.insert(*source);
            nodes.extend(targets.iter().copied());
        }
        if nodes.is_empty() {
            return TrustScores::default();
        }

        let d = config.damping.clamp(0.0, 1.0);
        let base = 1.0 - d;

        // Reverse edges: target → the sources that link to it.
        let mut inbound: BTreeMap<Hash, Vec<Hash>> = BTreeMap::new();
        for (source, targets) in &self.outbound {
            for target in targets {
                inbound.entry(*target).or_default().push(*source);
            }
        }

        let mut scores: BTreeMap<Hash, f32> = nodes.iter().map(|n| (*n, base)).collect();
        for _ in 0..config.iterations {
            let mut next: BTreeMap<Hash, f32> = BTreeMap::new();
            for node in &nodes {
                let mut acc = 0.0_f32;
                if let Some(sources) = inbound.get(node) {
                    for source in sources {
                        let degree = self.outbound.get(source).map_or(0, BTreeSet::len) as f32;
                        if degree > 0.0 {
                            acc += scores.get(source).copied().unwrap_or(base) / degree;
                        }
                    }
                }
                next.insert(*node, base + d * acc);
            }
            scores = next;
        }

        // Min–max normalize so the least-linked node is 0 and the most-linked is 1.
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for value in scores.values() {
            min = min.min(*value);
            max = max.max(*value);
        }
        let spread = max - min;
        let normalized = if spread <= f32::EPSILON {
            nodes.iter().map(|n| (*n, 0.0)).collect()
        } else {
            scores
                .into_iter()
                .map(|(node, value)| (node, ((value - min) / spread).clamp(0.0, 1.0)))
                .collect()
        };
        TrustScores { scores: normalized }
    }

    /// Rank the graph, then damp each content's trust by its hoster's stake
    /// weight and reputation (`damp_by_stake_and_reputation`). This is the
    /// one-call form the ranking path uses per `docs/ranking.md` §5–6.
    #[must_use]
    pub fn rank_damped(
        &self,
        config: &TrustConfig,
        stake: &std::collections::BTreeMap<Hash, f32>,
        reputation: &std::collections::BTreeMap<Hash, f32>,
    ) -> TrustScores {
        damp_by_stake_and_reputation(&self.rank(config), stake, reputation)
    }
}

/// Computed authority: `content_hash → trust in [0, 1]`.
#[derive(Clone, Debug, Default)]
pub struct TrustScores {
    scores: BTreeMap<Hash, f32>,
}

impl TrustScores {
    /// The trust for a content hash, `0.0` when it has no authority.
    #[must_use]
    pub fn get(&self, content_hash: &Hash) -> f32 {
        self.scores.get(content_hash).copied().unwrap_or(0.0)
    }

    /// Number of scored nodes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.scores.len()
    }

    /// Whether no node was scored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scores.is_empty()
    }
}

/// Damp a content's trust by its hoster's **stake weight** and **reputation**,
/// per `docs/ranking.md` §6: a cheap Sybil farm cannot outweigh an honest,
/// staked cluster. Each factor is clamped to `[0, 1]` so more stake or a better
/// reputation never inflates a score above the graph's own authority — they can
/// only leave it as is or pull it down.
///
/// `stake` and `reputation` are per content hash (the value the serving hoster
/// brings for that content). A missing entry counts as `0.0`, i.e. fully damped.
///
/// This is the network layer the graph-only [`TrustScores::rank`] is damped by;
/// the pure function shape means a consumer can recompute the damped order from
/// the committed data plus the known stake/reputation.
#[must_use]
pub fn damp_by_stake_and_reputation(
    scores: &TrustScores,
    stake: &std::collections::BTreeMap<Hash, f32>,
    reputation: &std::collections::BTreeMap<Hash, f32>,
) -> TrustScores {
    let mut damped: BTreeMap<Hash, f32> = BTreeMap::new();
    for (hash, trust) in &scores.scores {
        let stake_w = stake.get(hash).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let rep_w = reputation.get(hash).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        // Multiplicative damping: an honest staked node (both ≈ 1) keeps its
        // trust; a cheap Sybil (both small) is damped toward zero.
        damped.insert(*hash, trust * stake_w * rep_w);
    }
    TrustScores { scores: damped }
}

/// Rank content hashes by trust damped by hoster stake and reputation, most
/// authoritative first (`docs/ranking.md` §5–6). This is the order the ranking
/// path uses when it has the graph plus the per-content stake/reputation; a
/// cheap Sybil's content sinks below an honest, staked page even when the raw
/// graph trust is close.
#[must_use]
pub fn rank_damped_trust(
    graph: &TrustGraph,
    stake: &std::collections::BTreeMap<Hash, f32>,
    reputation: &std::collections::BTreeMap<Hash, f32>,
    config: &TrustConfig,
) -> Vec<Hash> {
    let damped = graph.rank_damped(config, stake, reputation);
    let mut order: Vec<(Hash, f32)> = damped.scores.iter().map(|(h, v)| (*h, *v)).collect();
    // Stable sort by damped trust, descending; ties break on the hash so the
    // order is deterministic.
    order.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    order.into_iter().map(|(h, _)| h).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(label: &str) -> Hash {
        Hash::of(label.as_bytes())
    }

    #[test]
    fn inbound_links_raise_trust() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("a"), &[h("c")]);
        graph.add_document(h("b"), &[h("c")]);

        let scores = graph.rank(&TrustConfig::default());
        // The linked-to page carries all the authority.
        assert_eq!(scores.get(&h("c")), 1.0);
        // The pure linkers have no inbound edges of their own.
        assert_eq!(scores.get(&h("a")), 0.0);
        assert_eq!(scores.get(&h("b")), 0.0);
        // Unknown content is unlinked.
        assert_eq!(scores.get(&h("z")), 0.0);
    }

    #[test]
    fn mutual_cycle_confers_no_authority() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("a"), &[h("b")]);
        graph.add_document(h("b"), &[h("a")]);

        let scores = graph.rank(&TrustConfig::default());
        // A ↔ B is symmetric: neither gains on the other.
        assert_eq!(scores.get(&h("a")), 0.0);
        assert_eq!(scores.get(&h("b")), 0.0);
    }

    #[test]
    fn authority_propagates_along_a_chain() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("a"), &[h("b")]);
        graph.add_document(h("b"), &[h("c")]);

        let scores = graph.rank(&TrustConfig::default());
        assert!(scores.get(&h("c")) > scores.get(&h("b")));
        assert!(scores.get(&h("b")) > scores.get(&h("a")));
    }

    #[test]
    fn duplicate_and_self_edges_are_collapsed() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("a"), &[h("c"), h("c"), h("a")]);

        assert_eq!(graph.len(), 1);
        let scores = graph.rank(&TrustConfig::default());
        // One document, one distinct target: the target still wins outright.
        assert_eq!(scores.get(&h("c")), 1.0);
    }

    #[test]
    fn empty_graph_is_empty() {
        let graph = TrustGraph::new();
        assert!(graph.is_empty());
        let scores = graph.rank(&TrustConfig::default());
        assert!(scores.is_empty());
        assert_eq!(scores.get(&h("x")), 0.0);
    }

    fn stake_rep(
        entries: &[(&str, f32, f32)],
    ) -> (
        std::collections::BTreeMap<Hash, f32>,
        std::collections::BTreeMap<Hash, f32>,
    ) {
        let mut stake = std::collections::BTreeMap::new();
        let mut reputation = std::collections::BTreeMap::new();
        for (label, stake_w, rep_w) in entries {
            stake.insert(h(label), *stake_w);
            reputation.insert(h(label), *rep_w);
        }
        (stake, reputation)
    }

    #[test]
    fn damping_keeps_an_honest_staked_node_and_damps_a_cheap_sybil() {
        // D → A → B → C. C is the authority page; A has inbound links so it
        // carries nonzero trust (it is the cheap Sybil farm).
        let mut graph = TrustGraph::new();
        graph.add_document(h("d"), &[h("a")]);
        graph.add_document(h("a"), &[h("b")]);
        graph.add_document(h("b"), &[h("c")]);
        let scores = graph.rank(&TrustConfig::default());
        assert!(
            scores.get(&h("a")) > 0.0,
            "the Sybil page should carry trust"
        );

        // C is served by an honest hoster: full stake and reputation.
        // A (the cheap Sybil farm) has low stake and reputation.
        let (stake, reputation) = stake_rep(&[("c", 1.0, 1.0), ("a", 0.01, 0.1)]);
        let damped = damp_by_stake_and_reputation(&scores, &stake, &reputation);

        // C's trust is unchanged by the honest hoster's full stake/reputation.
        assert!(
            (damped.get(&h("c")) - scores.get(&h("c"))).abs() < f32::EPSILON,
            "an honest hoster should keep the trust, got {} vs {}",
            damped.get(&h("c")),
            scores.get(&h("c"))
        );
        // A's trust is damped hard by the cheap Sybil's low stake/reputation.
        assert!(
            damped.get(&h("a")) < scores.get(&h("a")) * 0.02,
            "a cheap Sybil should be damped, got {} vs {}",
            damped.get(&h("a")),
            scores.get(&h("a"))
        );
        // The honest authority still beats the damped Sybil.
        assert!(damped.get(&h("c")) > damped.get(&h("a")));
    }

    #[test]
    fn damping_is_identity_at_full_stake_and_reputation() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("a"), &[h("b")]);
        graph.add_document(h("b"), &[h("c")]);
        let scores = graph.rank(&TrustConfig::default());
        let (stake, reputation) = stake_rep(&[("a", 1.0, 1.0), ("b", 1.0, 1.0), ("c", 1.0, 1.0)]);
        let damped = damp_by_stake_and_reputation(&scores, &stake, &reputation);
        for hash in [h("a"), h("b"), h("c")] {
            assert!(
                (damped.get(&hash) - scores.get(&hash)).abs() < f32::EPSILON,
                "full stake/reputation should be identity for {hash}"
            );
        }
    }

    #[test]
    fn rank_damped_trust_sinks_a_cheap_sybil_below_an_honest_page() {
        // The cheap Sybil page gets more raw graph trust than the honest page
        // (it is linked from everywhere), but it has almost no stake or
        // reputation, so damping must reorder them.
        let mut graph = TrustGraph::new();
        // The cheap Sybil is the hub: many distinct pages link to it, so it has
        // the highest raw graph trust. The honest page is a leaf pointed to by
        // one weak node, so it has lower raw trust. No edge runs Sybil → honest,
        // so the honest page is not boosted by the Sybil's authority.
        for i in 1..=6 {
            graph.add_document(h(&format!("hub{i}")), &[h("sybil")]);
        }
        graph.add_document(h("weak"), &[h("honest")]);
        let scores = graph.rank(&TrustConfig::default());
        assert!(
            scores.get(&h("sybil")) > scores.get(&h("honest")),
            "set up so the Sybil has higher raw trust, got sybil={} honest={}",
            scores.get(&h("sybil")),
            scores.get(&h("honest"))
        );

        let (stake, reputation) = stake_rep(&[("honest", 1.0, 1.0), ("sybil", 0.02, 0.05)]);
        let order = rank_damped_trust(&graph, &stake, &reputation, &TrustConfig::default());
        // After damping, the honest page ranks above the cheap Sybil.
        let honest_pos = order
            .iter()
            .position(|candidate| *candidate == h("honest"))
            .expect("honest ranked");
        let sybil_pos = order
            .iter()
            .position(|candidate| *candidate == h("sybil"))
            .expect("sybil ranked");
        assert!(
            honest_pos < sybil_pos,
            "damped order should put the honest page first: {order:?}"
        );
    }

    #[test]
    fn rank_damped_is_the_graph_rank_then_damped() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("d"), &[h("a")]);
        graph.add_document(h("a"), &[h("b")]);
        graph.add_document(h("b"), &[h("c")]);
        let (stake, reputation) = stake_rep(&[("c", 1.0, 1.0), ("a", 0.01, 0.1)]);
        let damped = graph.rank_damped(&TrustConfig::default(), &stake, &reputation);
        let plain = graph.rank(&TrustConfig::default());
        // rank_damped == damp_by_stake_and_reputation(rank).
        assert_eq!(damped.len(), plain.len());
        for hash in [h("a"), h("b"), h("c"), h("d")] {
            assert_eq!(
                damped.get(&hash),
                plain.get(&hash)
                    * stake.get(&hash).copied().unwrap_or(0.0)
                    * reputation.get(&hash).copied().unwrap_or(0.0)
            );
        }
    }

    #[test]
    fn damping_damps_missing_entries_to_zero() {
        let mut graph = TrustGraph::new();
        graph.add_document(h("a"), &[h("b")]);
        let scores = graph.rank(&TrustConfig::default());
        // Only "b" has stake/reputation; "a" is missing → fully damped.
        let (stake, reputation) = stake_rep(&[("b", 1.0, 1.0)]);
        let damped = damp_by_stake_and_reputation(&scores, &stake, &reputation);
        assert_eq!(damped.get(&h("a")), 0.0);
        assert_eq!(damped.get(&h("b")), scores.get(&h("b")));
    }
}
