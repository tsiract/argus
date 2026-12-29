//! The Proof-of-* family.
//!
//! | Proof | Question it answers | Who pays | Fault if it fails |
//! |-------|--------------------|----------|-------------------|
//! | **PoR** (retrieval) | "Are the bytes you returned the bytes I asked for?" | requester pays hoster | slash + reputation hit |
//! | **PoSt** (spacetime) | "Do you *still* hold the shard, right now?" | protocol drip | slash + evict |
//! | **PoRep** (replication) | "Is your copy a genuinely unique replica?" | one-time at commit | reject commitment |
//!
//! All three reduce to hash checks against committed Merkle roots — which is
//! exactly why they are *objectively provable* and therefore slashable. That
//! provability is the whole reason the token economy can disincentivize
//! cheating instead of just asking nicely.

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_core::merkle::{MerkleTree, verify_inclusion};
use argus_core::wire::{Challenge, ChallengeResponse, LeafOpening};
use argus_core::{ArgusError, Result};

/// **Proof-of-Retrieval**: verify returned bytes match the promised content hash.
///
/// # Errors
/// [`ArgusError::HashMismatch`] if the payload does not hash to `expected`.
pub fn verify_retrieval(expected: Hash, bytes: &[u8]) -> Result<()> {
    let actual = Hash::of(bytes);
    if actual == expected {
        Ok(())
    } else {
        Err(ArgusError::HashMismatch {
            expected: expected.to_string(),
            actual: actual.to_string(),
        })
    }
}

/// **Proof-of-Spacetime**: verify a hoster's openings against a shard root.
///
/// Every challenged leaf must open to a value that is included under
/// `shard_root`. Missing or non-verifying openings are a provable fault.
///
/// # Errors
/// [`ArgusError::InvalidProof`] if any opening fails, or if the response does
/// not answer every challenged leaf.
pub fn verify_storage_challenge(
    challenge: &Challenge,
    response: &ChallengeResponse,
    shard_root: Hash,
) -> Result<()> {
    if response.nonce != challenge.nonce {
        return Err(ArgusError::InvalidProof {
            subject: "PoSt nonce mismatch".into(),
        });
    }
    if response.openings.len() != challenge.leaves.len() {
        return Err(ArgusError::InvalidProof {
            subject: "PoSt incomplete openings".into(),
        });
    }
    for opening in &response.openings {
        if !verify_inclusion(shard_root, opening.value, &opening.proof) {
            return Err(ArgusError::InvalidProof {
                subject: format!("PoSt leaf {} not included", opening.index),
            });
        }
    }
    Ok(())
}

/// **Proof-of-Spacetime** (hoster side): answer a [`Challenge`] from a shard tree.
///
/// This is the honest hoster's half of the PoSt exchange: for every challenged
/// leaf it returns the leaf value and its inclusion proof against the shard
/// root. A hoster that deleted the block cannot produce the value, and a forged
/// opening fails [`verify_storage_challenge`] — which is what makes the fault
/// provable. Leaves beyond the tree are skipped (the verifier then sees a short
/// response and rejects it).
#[must_use]
pub fn answer_storage_challenge(tree: &MerkleTree, challenge: &Challenge) -> ChallengeResponse {
    let openings = challenge
        .leaves
        .iter()
        .filter_map(|&leaf| {
            let index = usize::try_from(leaf).ok()?;
            let value = tree.leaf(index)?;
            let proof = tree.proof(index)?;
            Some(LeafOpening {
                index: leaf,
                value,
                proof,
            })
        })
        .collect();
    ChallengeResponse {
        shard: challenge.shard,
        openings,
        nonce: challenge.nonce,
        shard_root: tree.root(),
    }
}

/// **Proof-of-Replication** (sealing) — a unique replica tag.
///
/// `tag_i = H(commitment ‖ replica_index i ‖ hoster_id)`, exactly the formula
/// in [docs/protocols/proof-of-replication.md]. Because both `replica_index`
/// and `hoster_id` enter the hash, two *physical* copies under one hoster
/// derive **different** tags — so a single stored copy cannot answer for two
/// distinct replicas without a shared tag, which [`crate::seal`] catches as a
/// provable fault. The tag is a public function of public inputs, so any
/// validator can re-derive it; [`crate::seal::Seal::derive`] wraps this with
/// the store-time `tag → root` bookkeeping.
#[must_use]
pub fn replica_tag(commitment: Hash, replica: u32, hoster: NodeId) -> Hash {
    Hash::combine(&[commitment, Hash::of(&replica.to_le_bytes()), hoster.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieval_rejects_tampered_bytes() {
        let h = Hash::of(b"genuine");
        assert!(verify_retrieval(h, b"genuine").is_ok());
        assert!(matches!(
            verify_retrieval(h, b"tampered"),
            Err(ArgusError::HashMismatch { .. })
        ));
    }
}
