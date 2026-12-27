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
//! project's "Trust term coupling" risk mitigation). The network-level damping
//! by hoster **stake weight** and **reputation** (`docs/ranking.md` §5) is
//! applied where that stake/reputation data lives; here we implement the
//! graph-only core those layers damp.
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
}
