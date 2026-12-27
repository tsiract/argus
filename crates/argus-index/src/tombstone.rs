//! Tombstones: provable removal of documents from the index.
//!
//! Deletion is a first-class, *committed* operation, not a silent absence. When
//! a document is removed — by an owner request, an expiry, or a re-crawl that
//! supersedes it — its content hash is **buried** in a [`TombstoneSet`]. The set
//! commits to a Merkle [`root`](TombstoneSet::root), folded into the epoch
//! snapshot, so:
//!
//! - a client can **prove a document was removed** (a membership proof against
//!   the committed root), and
//! - a hoster still serving tombstoned bytes can be **proven** to be serving
//!   retired content — the same objective evidence that prices every other lie.
//!
//! Keying on **content hash** (not doc id) means re-crawling the *same* bytes
//! does not resurrect them: identical content stays buried.

use std::collections::BTreeMap;

use argus_core::crypto::{Hash, MerkleProof};
use argus_core::merkle::{MerkleTree, verify_inclusion};
use argus_core::time::Epoch;

/// The set of retired content hashes, with the epoch each was retired in.
#[derive(Clone, Debug, Default)]
pub struct TombstoneSet {
    removed: BTreeMap<Hash, Epoch>,
}

impl TombstoneSet {
    /// Create an empty tombstone set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Bury `content_hash`, recorded as removed in `epoch`. Idempotent — a hash
    /// already buried keeps its original epoch.
    pub fn bury(&mut self, content_hash: Hash, epoch: Epoch) {
        self.removed.entry(content_hash).or_insert(epoch);
    }

    /// Whether `content_hash` has been retired.
    #[must_use]
    pub fn is_buried(&self, content_hash: &Hash) -> bool {
        self.removed.contains_key(content_hash)
    }

    /// The epoch `content_hash` was retired in, if buried.
    #[must_use]
    pub fn buried_at(&self, content_hash: &Hash) -> Option<Epoch> {
        self.removed.get(content_hash).copied()
    }

    /// Number of buried hashes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.removed.len()
    }

    /// Whether nothing has been buried.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty()
    }

    /// The Merkle root over the buried set (ordered by content hash), folded
    /// into the epoch snapshot.
    #[must_use]
    pub fn root(&self) -> Hash {
        let leaves = self
            .removed
            .iter()
            .map(|(h, e)| Self::leaf(*h, *e))
            .collect();
        MerkleTree::new(leaves).root()
    }

    /// The leaf commitment for `(content_hash, epoch)` — binds *what* was
    /// removed and *when*.
    #[must_use]
    pub fn leaf(content_hash: Hash, epoch: Epoch) -> Hash {
        let mut buf = [0u8; 40];
        buf[..32].copy_from_slice(&content_hash.0);
        buf[32..].copy_from_slice(&epoch.0.to_le_bytes());
        Hash::of(&buf)
    }

    /// A membership proof that `content_hash` is retired, with the epoch it was
    /// recorded in. `None` if it was never buried.
    #[must_use]
    pub fn prove(&self, content_hash: &Hash) -> Option<(Epoch, MerkleProof)> {
        let epoch = *self.removed.get(content_hash)?;
        let leaves: Vec<Hash> = self
            .removed
            .iter()
            .map(|(h, e)| Self::leaf(*h, *e))
            .collect();
        let index = self.removed.keys().position(|h| h == content_hash)?;
        let proof = MerkleTree::new(leaves).proof(index)?;
        Some((epoch, proof))
    }

    /// Verify a removal proof against a committed `root`.
    #[must_use]
    pub fn verify(root: Hash, content_hash: Hash, epoch: Epoch, proof: &MerkleProof) -> bool {
        verify_inclusion(root, Self::leaf(content_hash, epoch), proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(n: u8) -> Hash {
        Hash([n; 32])
    }

    #[test]
    fn burying_marks_and_roots_deterministically() {
        let mut set = TombstoneSet::new();
        set.bury(hash(1), Epoch(5));
        set.bury(hash(2), Epoch(6));
        assert!(set.is_buried(&hash(1)));
        assert!(!set.is_buried(&hash(3)));
        assert_eq!(set.buried_at(&hash(2)), Some(Epoch(6)));
        assert_eq!(set.root(), set.root(), "root is deterministic");
    }

    #[test]
    fn removal_is_provable() {
        let mut set = TombstoneSet::new();
        for n in 1..=5 {
            set.bury(hash(n), Epoch(u64::from(n)));
        }
        let root = set.root();
        for n in 1..=5u8 {
            let (epoch, proof) = set.prove(&hash(n)).expect("buried hash has a proof");
            assert!(TombstoneSet::verify(root, hash(n), epoch, &proof));
        }
    }

    #[test]
    fn a_removal_proof_does_not_verify_against_a_wrong_hash() {
        let mut set = TombstoneSet::new();
        set.bury(hash(1), Epoch(1));
        set.bury(hash(2), Epoch(2));
        let root = set.root();
        let (epoch, proof) = set.prove(&hash(1)).expect("proof");
        assert!(!TombstoneSet::verify(root, hash(2), epoch, &proof));
    }

    #[test]
    fn burying_the_same_hash_twice_keeps_the_first_epoch() {
        let mut set = TombstoneSet::new();
        set.bury(hash(1), Epoch(3));
        set.bury(hash(1), Epoch(9));
        assert_eq!(set.buried_at(&hash(1)), Some(Epoch(3)));
        assert_eq!(set.len(), 1);
    }
}
