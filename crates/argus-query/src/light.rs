//! Light client: **verify-only** consumption of a search result set.
//!
//! The app-facing (shape A) and embedded (shape B/C) clients share exactly one
//! job — take a result set a server or portal returned, prove every hit is the
//! one that was committed, and re-order on the *client*. There is no storage
//! and no hosting here, only verification, which is what makes this the piece a
//! phone can embed. See `docs/mobile.md`.
//!
//! The commitment is a Merkle tree over one [`result_leaf`] per hit. A server
//! builds the tree and returns its [`results_root`] plus a proof per hit; a
//! client rebuilds each leaf and checks inclusion, so no field of a hit — not
//! its URL, not its content hash, not its score — can be altered in transit
//! without the proof failing. Survivors are then sorted by the client, so the
//! server's ordering is never taken on faith.

use argus_core::crypto::{Hash, MerkleProof};
use argus_core::merkle::{MerkleTree, verify_inclusion};

/// Canonical Merkle leaf for one app-facing search result.
///
/// Binds a hit's URL, content hash, and score — the exact identity a `/search`
/// hit exposes. Two parties given the same result derive the same leaf, so the
/// server's [`results_root`] commits the returned list and a client can prove
/// any single hit is in it, unaltered.
#[must_use]
pub fn result_leaf(url: &str, content_hash: Hash, score: f32) -> Hash {
    Hash::combine(&[
        Hash::of(url.as_bytes()),
        content_hash,
        Hash::of(&score.to_bits().to_le_bytes()),
    ])
}

/// The Merkle root committing a response's result leaves, in response order.
#[must_use]
pub fn results_root(leaves: &[Hash]) -> Hash {
    MerkleTree::new(leaves.to_vec()).root()
}

/// One result as the light client received it, before verification.
#[derive(Clone, Debug, PartialEq)]
pub struct LightHit {
    /// Source URL.
    pub url: String,
    /// The score the server reported (untrusted until the leaf verifies).
    pub score: f32,
    /// Content hash the hit is anchored to.
    pub content_hash: Hash,
}

impl LightHit {
    /// This hit's [`result_leaf`], the value a proof opens.
    #[must_use]
    pub fn leaf(&self) -> Hash {
        result_leaf(&self.url, self.content_hash, self.score)
    }
}

/// Outcome of verifying and re-ranking a result set.
#[derive(Clone, Debug, Default)]
pub struct LightOutcome {
    /// Hits whose inclusion proof verified, ordered by the **client**.
    pub hits: Vec<LightHit>,
    /// Hits dropped because their proof did not verify (or was missing).
    pub rejected: usize,
}

impl LightOutcome {
    /// How many hits were offered in total.
    #[must_use]
    pub fn offered(&self) -> usize {
        self.hits.len() + self.rejected
    }
}

/// Verify a result set against `root`, then re-rank the survivors client-side.
///
/// A hit is kept only if its [`LightHit::leaf`] verifies under `root` with the
/// matching proof; a missing proof counts as a rejection. Survivors are sorted
/// by score descending with a URL tie-break, so the order is deterministic and
/// derived entirely on the client — never inherited from the server.
#[must_use]
pub fn verify_and_rank(root: Hash, hits: &[LightHit], proofs: &[MerkleProof]) -> LightOutcome {
    let mut verified: Vec<LightHit> = Vec::new();
    let mut rejected = 0usize;
    for (index, hit) in hits.iter().enumerate() {
        match proofs.get(index) {
            Some(proof) if verify_inclusion(root, hit.leaf(), proof) => {
                verified.push(hit.clone());
            }
            _ => rejected += 1,
        }
    }
    verified.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.url.cmp(&b.url))
    });
    LightOutcome {
        hits: verified,
        rejected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str, score: f32, content: u8) -> LightHit {
        LightHit {
            url: url.to_owned(),
            score,
            content_hash: Hash([content; 32]),
        }
    }

    /// A committed result set plus a verifying proof per hit.
    fn committed(hits: &[LightHit]) -> (Hash, Vec<MerkleProof>) {
        let tree = MerkleTree::new(hits.iter().map(LightHit::leaf).collect());
        let proofs = (0..hits.len())
            .map(|i| tree.proof(i).expect("leaf has a proof"))
            .collect();
        (tree.root(), proofs)
    }

    #[test]
    fn result_leaf_binds_every_field() {
        let base = result_leaf("https://a.example", Hash([1; 32]), 1.5);
        // Deterministic.
        assert_eq!(base, result_leaf("https://a.example", Hash([1; 32]), 1.5));
        // Any field change changes the leaf.
        assert_ne!(base, result_leaf("https://b.example", Hash([1; 32]), 1.5));
        assert_ne!(base, result_leaf("https://a.example", Hash([2; 32]), 1.5));
        assert_ne!(base, result_leaf("https://a.example", Hash([1; 32]), 1.6));
    }

    #[test]
    fn honest_results_verify_and_are_re_ranked_client_side() {
        // The server returns the *wrong* order (ascending score); the client
        // must re-sort descending on its own.
        let hits = vec![
            hit("https://low.example", 1.0, 1),
            hit("https://mid.example", 2.0, 2),
            hit("https://high.example", 3.0, 3),
        ];
        let (root, proofs) = committed(&hits);

        let outcome = verify_and_rank(root, &hits, &proofs);
        assert_eq!(outcome.rejected, 0);
        assert_eq!(outcome.offered(), 3);
        assert_eq!(
            outcome
                .hits
                .iter()
                .map(|h| h.url.as_str())
                .collect::<Vec<_>>(),
            vec![
                "https://high.example",
                "https://mid.example",
                "https://low.example",
            ]
        );
    }

    #[test]
    fn a_tampered_hit_is_rejected() {
        let hits = vec![
            hit("https://a.example", 1.0, 1),
            hit("https://b.example", 2.0, 2),
        ];
        let (root, proofs) = committed(&hits);

        // The middleman inflates a score in transit; its proof no longer opens.
        let mut tampered = hits.clone();
        tampered[0].score = 99.0;
        let outcome = verify_and_rank(root, &tampered, &proofs);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].url, "https://b.example");
        assert_eq!(outcome.rejected, 1);
    }

    #[test]
    fn a_missing_proof_is_rejected() {
        let hits = vec![
            hit("https://a.example", 1.0, 1),
            hit("https://b.example", 2.0, 2),
        ];
        let (root, mut proofs) = committed(&hits);
        proofs.pop(); // the second hit arrives with no proof

        let outcome = verify_and_rank(root, &hits, &proofs);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].url, "https://a.example");
        assert_eq!(outcome.rejected, 1);
    }

    #[test]
    fn results_root_matches_the_leaf_count() {
        let hits = vec![hit("https://a.example", 1.0, 1)];
        let leaves: Vec<Hash> = hits.iter().map(LightHit::leaf).collect();
        assert_eq!(results_root(&leaves), committed(&hits).0);
    }
}
