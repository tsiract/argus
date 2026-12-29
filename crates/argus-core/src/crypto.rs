//! Cryptographic primitives: content hashing and the [`Hash`] newtype.
//!
//! Argus uses **BLAKE3** for content addressing — fast, parallel, and a
//! 256-bit output that doubles as a Merkle-tree building block. Signatures are
//! abstracted behind [`Signer`] so the concrete scheme (Ed25519 in production)
//! can be swapped without touching call sites.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A 256-bit BLAKE3 content hash.
///
/// This is the atom of the whole system: a document is its hash, a shard
/// commitment is a hash of hashes, and a retrieval is only valid if the bytes
/// return the hash that was promised.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    /// The all-zero hash, used as a placeholder for "none".
    #[must_use]
    pub const fn zero() -> Self {
        Self([0u8; 32])
    }

    /// Content-addressed hash of an arbitrary byte slice.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    /// Hash of the concatenation of several hashes — the Merkle interior node.
    #[must_use]
    pub fn combine(parts: &[Hash]) -> Self {
        let mut hasher = blake3::Hasher::new();
        for part in parts {
            hasher.update(&part.0);
        }
        Self(*hasher.finalize().as_bytes())
    }

    /// Parse from a 64-character lowercase hex string.
    pub fn from_hex(s: &str) -> Result<Self, hex::FromHexError> {
        let mut out = [0u8; 32];
        hex::decode_to_slice(s, &mut out)?;
        Ok(Self(out))
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(self.0))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(&self.0[..8]))
    }
}

/// Something that can produce detached signatures over byte messages.
///
/// Implemented by the concrete Ed25519 key type in `argus-net`; kept as a trait
/// here so `argus-core` stays dependency-light and pure.
pub trait Signer {
    /// Sign a message, returning the detached signature bytes.
    fn sign(&self, message: &[u8]) -> Vec<u8>;
    /// Verify a detached signature against this signer's public identity.
    fn verify(&self, message: &[u8], signature: &[u8]) -> bool;
    /// The public identity (hash of the public key) this signer controls.
    fn node_id(&self) -> crate::ids::NodeId;
}

/// Something that can check detached signatures for a known public identity —
/// the verify-only counterpart of [`Signer`].
///
/// A node keeps one of these per *peer*, so it can check a peer's signatures
/// (handshakes, `CrawledDoc`s, and — via [`argus-consensus`] — committee
/// co-signatures on a `SnapshotCommit`) without ever holding the peer's secret.
/// Like [`Signer`], it stays here so `argus-core` never depends on the concrete
/// scheme.
///
/// [`argus-consensus`]: https://docs.rs/argus-consensus
pub trait Verifier {
    /// The identity a signature must belong to.
    fn node_id(&self) -> crate::ids::NodeId;
    /// Verify a detached signature over `message`.
    fn verify(&self, message: &[u8], signature: &[u8]) -> bool;
}

/// Merkle inclusion proof placeholder shared by index and storage proofs.
///
/// The concrete verification lives in `argus-index` (for SMT proofs) and
/// `argus-storage` (for PoR/PoSt); the wire shape lives here so peers agree on
/// the format.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MerkleProof {
    /// Sibling hashes from leaf to root, bottom-up.
    pub siblings: Vec<Hash>,
    /// Position of the leaf within the tree (bitmask of left/right turns).
    pub path: u64,
}
