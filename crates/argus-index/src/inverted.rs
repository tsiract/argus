//! The inverted index: postings lists and their Merkle commitments.
//!
//! A [`Posting`] is one occurrence record for a term in a document. The
//! [`InvertedIndex`] groups postings by [`TermHash`]. Each term's postings are
//! hashed into a Merkle tree so a hoster can return a *provable* answer: the
//! client checks the returned postings against the committed root, which is
//! what stops a hoster from injecting or hiding documents.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, ShardId, TermHash};
use argus_core::merkle::MerkleTree;

/// A single posting: a document containing the term, with term frequency and
/// positions (positions enable phrase queries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posting {
    /// The document.
    pub doc_id: DocId,
    /// Term frequency in that document.
    pub tf: u32,
    /// Token positions within the document.
    pub positions: Vec<u32>,
}

impl Posting {
    /// Deterministic byte encoding, used as a Merkle leaf.
    #[must_use]
    pub fn leaf_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(20 + self.positions.len() * 4);
        out.extend_from_slice(self.doc_id.0.as_bytes());
        out.extend_from_slice(&self.tf.to_le_bytes());
        for p in &self.positions {
            out.extend_from_slice(&p.to_le_bytes());
        }
        out
    }

    /// The Merkle leaf hash of this posting.
    #[must_use]
    pub fn leaf_hash(&self) -> Hash {
        Hash::of(&self.leaf_bytes())
    }
}

/// The postings store: `term -> ordered postings`.
#[derive(Clone, Debug, Default)]
pub struct InvertedIndex {
    postings: BTreeMap<TermHash, Vec<Posting>>,
}

impl InvertedIndex {
    /// Create an empty index.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a posting for `term`.
    pub fn insert(&mut self, term: TermHash, posting: Posting) {
        self.postings.entry(term).or_default().push(posting);
    }

    /// The postings for `term`.
    #[must_use]
    pub fn lookup(&self, term: TermHash) -> &[Posting] {
        self.postings.get(&term).map_or(&[], Vec::as_slice)
    }

    /// Remove every posting belonging to `doc_id`, returning how many were
    /// dropped. Terms left with no postings are pruned. Needed when a document
    /// is re-crawled and replaced: the stale postings must not linger.
    pub fn remove_doc(&mut self, doc_id: &DocId) -> usize {
        let mut removed = 0;
        let mut emptied = Vec::new();
        for (term, postings) in self.postings.iter_mut() {
            let before = postings.len();
            postings.retain(|p| p.doc_id != *doc_id);
            removed += before - postings.len();
            if postings.is_empty() {
                emptied.push(*term);
            }
        }
        for term in emptied {
            self.postings.remove(&term);
        }
        removed
    }

    /// Number of distinct terms.
    #[must_use]
    pub fn term_count(&self) -> usize {
        self.postings.len()
    }

    /// Total postings across all terms — a proxy for index size.
    #[must_use]
    pub fn posting_count(&self) -> usize {
        self.postings.values().map(Vec::len).sum()
    }

    /// Merkle root over one term's postings (the value committed into the
    /// snapshot's SMT).
    #[must_use]
    pub fn postings_root(&self, term: TermHash) -> Hash {
        let leaves = self.lookup(term).iter().map(Posting::leaf_hash).collect();
        MerkleTree::new(leaves).root()
    }

    /// Merkle root over all terms (a whole-shard commitment).
    #[must_use]
    pub fn shard_root(&self) -> Hash {
        let leaves = self
            .postings
            .keys()
            .map(|term| self.postings_root(*term))
            .collect();
        MerkleTree::new(leaves).root()
    }

    /// Per-**shard** Merkle roots, keyed by shard id, over `shard_count`
    /// shards. Each shard's root folds the postings roots of every term that
    /// hashes into it; the epoch snapshot folds these into its `index_root`.
    ///
    /// This is the real term-sharded commitment: a shard's hoster commits only
    /// to the terms it holds, and a client can verify a hit against the one
    /// shard root it belongs to.
    #[must_use]
    pub fn shard_roots(&self, shard_count: u16) -> BTreeMap<ShardId, Hash> {
        let mut grouped: BTreeMap<ShardId, Vec<Hash>> = BTreeMap::new();
        for term in self.postings.keys() {
            let shard = ShardId::of_term(*term, shard_count);
            grouped
                .entry(shard)
                .or_default()
                .push(self.postings_root(*term));
        }
        grouped
            .into_iter()
            .map(|(shard, leaves)| (shard, MerkleTree::new(leaves).root()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posting(n: u8) -> Posting {
        Posting {
            doc_id: DocId::new(),
            tf: u32::from(n),
            positions: vec![u32::from(n)],
        }
    }

    #[test]
    fn inserts_and_roots() {
        let mut index = InvertedIndex::new();
        let term = TermHash::of("rust");
        index.insert(term, posting(1));
        index.insert(term, posting(2));
        assert_eq!(index.lookup(term).len(), 2);
        assert_eq!(index.posting_count(), 2);
        // Root is stable for a fixed set of postings.
        let root = index.postings_root(term);
        assert_eq!(index.postings_root(term), root);
    }

    #[test]
    fn shard_roots_are_deterministic_and_content_bound() {
        let mut index = InvertedIndex::new();
        for term in ["rust", "search", "peer", "node", "index", "proof"] {
            index.insert(TermHash::of(term), posting(1));
        }
        let a = index.shard_roots(4);
        let b = index.shard_roots(4);
        assert_eq!(a, b, "per-shard roots are deterministic");
        assert!(!a.is_empty());
        for term in ["rust", "search", "peer", "node", "index", "proof"] {
            let shard = ShardId::of_term(TermHash::of(term), 4);
            assert!(a.contains_key(&shard), "shard for {term} is committed");
        }

        // A new posting for one term moves exactly that term's shard, no other.
        let touched = ShardId::of_term(TermHash::of("rust"), 4);
        index.insert(TermHash::of("rust"), posting(2));
        let after = index.shard_roots(4);
        assert_ne!(after.get(&touched), a.get(&touched), "the shard changed");
        for (shard, root) in &a {
            if *shard != touched {
                assert_eq!(
                    after.get(shard),
                    Some(root),
                    "untouched shard {shard} moved"
                );
            }
        }
    }

    #[test]
    fn remove_doc_prunes_and_empties() {
        let mut index = InvertedIndex::new();
        let term = TermHash::of("rust");
        let keep = Posting {
            doc_id: DocId::new(),
            tf: 1,
            positions: vec![0],
        };
        let drop = Posting {
            doc_id: DocId::new(),
            tf: 1,
            positions: vec![1],
        };
        index.insert(term, keep.clone());
        index.insert(term, drop.clone());
        assert_eq!(index.remove_doc(&drop.doc_id), 1);
        assert_eq!(index.lookup(term), std::slice::from_ref(&keep));
        assert_eq!(index.remove_doc(&keep.doc_id), 1);
        assert_eq!(index.term_count(), 0, "emptied terms are pruned");
    }
}
