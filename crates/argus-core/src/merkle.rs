//! A minimal binary Merkle tree with inclusion proofs.
//!
//! Shared by two subsystems:
//! - **Index**: committing `(term -> postings_root)` into a snapshot root, so a
//!   hoster can prove a returned posting came from the committed snapshot.
//! - **Storage**: committing shard leaves into a shard root, so a PoSt
//!   challenge can be answered with an opening proof.
//!
//! This is an in-memory reference implementation; a production node persists
//! the layers or rebuilds them incrementally from the on-disk postings.

use crate::crypto::{Hash, MerkleProof};

/// An immutable binary Merkle tree built over a list of leaf hashes.
#[derive(Clone, Debug)]
pub struct MerkleTree {
    /// `layers[0]` are the leaves; the last layer holds the single root.
    layers: Vec<Vec<Hash>>,
}

impl MerkleTree {
    /// Build a tree from leaf hashes. An empty input yields the empty root.
    #[must_use]
    pub fn new(leaves: Vec<Hash>) -> Self {
        if leaves.is_empty() {
            return Self {
                layers: vec![vec![Hash::of(b"")]],
            };
        }
        let mut layers = vec![leaves.clone()];
        let mut current = leaves;
        while current.len() > 1 {
            let mut next = Vec::with_capacity(current.len().div_ceil(2));
            for pair in current.chunks(2) {
                let node = if pair.len() == 2 {
                    Hash::combine(&[pair[0], pair[1]])
                } else {
                    // Odd leaf: duplicate it to keep the tree balanced.
                    Hash::combine(&[pair[0], pair[0]])
                };
                next.push(node);
            }
            layers.push(next.clone());
            current = next;
        }
        Self { layers }
    }

    /// The Merkle root.
    #[must_use]
    pub fn root(&self) -> Hash {
        self.layers
            .last()
            .and_then(|layer| layer.first())
            .copied()
            .unwrap_or_else(|| Hash::of(b""))
    }

    /// Number of leaves under the tree.
    #[must_use]
    pub fn len(&self) -> usize {
        self.layers.first().map_or(0, Vec::len)
    }

    /// Whether the tree has no leaves.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The leaf hash at `index`, if present — what a PoSt opening reveals.
    #[must_use]
    pub fn leaf(&self, index: usize) -> Option<Hash> {
        self.layers
            .first()
            .and_then(|layer| layer.get(index))
            .copied()
    }

    /// Produce an inclusion proof for the leaf at `index`.
    #[must_use]
    pub fn proof(&self, index: usize) -> Option<MerkleProof> {
        if index >= self.len() {
            return None;
        }
        let mut idx = index;
        let mut siblings = Vec::new();
        let mut path = 0u64;
        // Walk every layer except the root layer.
        for layer in &self.layers[..self.layers.len().saturating_sub(1)] {
            let sibling_idx = if idx % 2 == 0 { idx + 1 } else { idx - 1 };
            let sibling = if sibling_idx < layer.len() {
                layer[sibling_idx]
            } else {
                layer[idx] // duplicate-last case
            };
            siblings.push(sibling);
            if idx % 2 == 1 {
                path |= 1u64 << (siblings.len() - 1);
            }
            idx /= 2;
        }
        Some(MerkleProof { siblings, path })
    }
}

/// Verify a leaf is included under `root` using `proof`.
///
/// Fails closed on malformed proofs: the `path` is a `u64` bitmask and can
/// address at most 64 levels, so a proof carrying more siblings than that is
/// rejected outright rather than shifting the path out of range. This is a
/// peer-supplied input and must never panic (see `tests/fuzz.rs`).
#[must_use]
pub fn verify_inclusion(root: Hash, leaf: Hash, proof: &MerkleProof) -> bool {
    if proof.siblings.len() > 64 {
        return false;
    }
    let mut acc = leaf;
    for (level, sibling) in proof.siblings.iter().enumerate() {
        acc = if (proof.path >> level) & 1 == 1 {
            Hash::combine(&[*sibling, acc])
        } else {
            Hash::combine(&[acc, *sibling])
        };
    }
    acc == root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_stable_and_proofs_verify() {
        let leaves: Vec<Hash> = (0..100u32).map(|i| Hash::of(&i.to_le_bytes())).collect();
        let tree = MerkleTree::new(leaves.clone());
        assert_eq!(tree.len(), 100);

        let root = tree.root();
        // Rebuilding yields the same root deterministically.
        assert_eq!(MerkleTree::new(leaves.clone()).root(), root);

        for (i, leaf) in leaves.iter().enumerate() {
            let proof = tree.proof(i).expect("leaf has a proof");
            assert!(
                verify_inclusion(root, *leaf, &proof),
                "leaf {i} must verify"
            );
        }
    }

    #[test]
    fn tampered_leaf_fails() {
        let leaves: Vec<Hash> = (0..8u32).map(|i| Hash::of(&i.to_le_bytes())).collect();
        let tree = MerkleTree::new(leaves);
        let root = tree.root();
        let proof = tree.proof(3).unwrap();
        let forged = Hash::of(b"forged");
        assert!(!verify_inclusion(root, forged, &proof));
    }
}
