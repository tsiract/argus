//! The content-anchored link graph, and its per-epoch commitment.
//!
//! Ranking's authority term ([`argus_query::trust`](../../argus-query)) runs
//! over a graph whose **edges are `content_hash → content_hash`**, not URLs.
//! That is the anti-farming property in [docs/ranking.md §5]: to add an edge a
//! farmer must *host the target's actual bytes*, which are content-addressed
//! and must pass PoSt every epoch — a recurring, slashable cost rather than a
//! one-time link.
//!
//! [`LinkGraph`] is the committed object: the deduplicated edge set plus a
//! Merkle [`root`](LinkGraph::root) folded into the epoch snapshot. Because the
//! edge set is committed, editing the graph later is a fork, not a silent rewrite.

use std::collections::{BTreeMap, BTreeSet};

use argus_core::crypto::Hash;
use argus_core::merkle::MerkleTree;

use crate::forward::ForwardIndex;

/// A directed edge in the content graph.
pub type Edge = (Hash, Hash);

/// The committed content-anchored link graph.
#[derive(Clone, Debug, Default)]
pub struct LinkGraph {
    edges: BTreeSet<Edge>,
}

impl LinkGraph {
    /// Create an empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a `from → to` edge (idempotent).
    pub fn add_edge(&mut self, from: Hash, to: Hash) {
        self.edges.insert((from, to));
    }

    /// Build the graph from every document's outbound links in a
    /// [`ForwardIndex`].
    #[must_use]
    pub fn from_forward(forward: &ForwardIndex) -> Self {
        let mut graph = Self::new();
        for record in forward.iter() {
            for target in &record.links {
                graph.add_edge(record.content_hash, *target);
            }
        }
        graph
    }

    /// Iterate over the edges, ordered by `(from, to)`.
    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        self.edges.iter()
    }

    /// Number of distinct edges.
    #[must_use]
    pub fn len(&self) -> usize {
        self.edges.len()
    }

    /// Whether the graph has no edges.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    /// Out-degree of `from` — how many documents it links to.
    #[must_use]
    pub fn out_degree(&self, from: &Hash) -> usize {
        self.edges.iter().filter(|(f, _)| f == from).count()
    }

    /// In-degree of `to` — how many documents link to it (its authority input).
    #[must_use]
    pub fn in_degree(&self, to: &Hash) -> usize {
        self.edges.iter().filter(|(_, t)| t == to).count()
    }

    /// Adjacency list `to → [from]`, the form `Trust(d)` iterates.
    #[must_use]
    pub fn reverse_adjacency(&self) -> BTreeMap<Hash, Vec<Hash>> {
        let mut inbound: BTreeMap<Hash, Vec<Hash>> = BTreeMap::new();
        for (from, to) in &self.edges {
            inbound.entry(*to).or_default().push(*from);
        }
        inbound
    }

    /// The Merkle root over the edge set (ordered), folded into the epoch
    /// snapshot so the graph is committed, not merely stored.
    #[must_use]
    pub fn root(&self) -> Hash {
        let leaves = self
            .edges
            .iter()
            .map(|(from, to)| Self::leaf(*from, *to))
            .collect();
        MerkleTree::new(leaves).root()
    }

    /// The leaf commitment for a single edge.
    #[must_use]
    pub fn leaf(from: Hash, to: Hash) -> Hash {
        let mut buf = [0u8; 64];
        buf[..32].copy_from_slice(&from.0);
        buf[32..].copy_from_slice(&to.0);
        Hash::of(&buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::ids::DocId;

    fn hash(n: u8) -> Hash {
        Hash([n; 32])
    }

    #[test]
    fn edges_dedup_and_root_is_order_independent() {
        let mut graph = LinkGraph::new();
        graph.add_edge(hash(1), hash(2));
        graph.add_edge(hash(1), hash(2)); // duplicate
        graph.add_edge(hash(2), hash(3));
        assert_eq!(graph.len(), 2);
        let root = graph.root();

        // Adding the same edges in a different order yields the same root.
        let mut other = LinkGraph::new();
        other.add_edge(hash(2), hash(3));
        other.add_edge(hash(1), hash(2));
        assert_eq!(other.root(), root);
    }

    #[test]
    fn degrees_and_adjacency_are_correct() {
        let mut graph = LinkGraph::new();
        graph.add_edge(hash(1), hash(9));
        graph.add_edge(hash(2), hash(9));
        graph.add_edge(hash(1), hash(8));
        assert_eq!(graph.in_degree(&hash(9)), 2);
        assert_eq!(graph.out_degree(&hash(1)), 2);
        let adj = graph.reverse_adjacency();
        assert_eq!(adj.get(&hash(9)), Some(&vec![hash(1), hash(2)]));
    }

    #[test]
    fn builds_from_a_forward_index() {
        let mut forward = ForwardIndex::new();
        forward.put(crate::DocRecord {
            doc_id: DocId::new(),
            source_url: "https://a".into(),
            content_hash: hash(1),
            fetched_at_unix: 0,
            terms: Vec::new(),
            links: vec![hash(9)],
        });
        let graph = LinkGraph::from_forward(&forward);
        assert_eq!(graph.len(), 1);
        assert_eq!(graph.in_degree(&hash(9)), 1);
    }
}
