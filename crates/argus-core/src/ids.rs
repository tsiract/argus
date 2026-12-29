//! Strongly-typed identifiers.
//!
//! Every identifier is a newtype so the compiler prevents passing a shard id
//! where a document id is expected — the single most common class of bug in a
//! distributed index.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::crypto::Hash;

/// Document identifier: a time-ordered UUIDv7 assigned at crawl time.
///
/// UUIDv7 keeps ids roughly monotonic, which makes range scans and log
/// compaction friendlier than random UUIDv4 without leaking a counter.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DocId(pub uuid::Uuid);

impl DocId {
    /// Mint a fresh time-ordered document id.
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }

    /// Build a document id from a number, deterministically. Used when a
    /// snapshot is restored so the rebuilt index reproduces the same ids (and
    /// therefore the same postings/root) every time.
    #[must_use]
    pub fn from_number(n: u128) -> Self {
        Self(uuid::Uuid::from_u128(n))
    }
}

impl Default for DocId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Debug for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "doc:{}", self.0)
    }
}

/// Stable network identity of a peer, derived from its public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub Hash);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(&self.0.0[..8]))
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node:{self}")
    }
}

/// Index shard handled by a hoster. Shards are derived from a [`TermHash`] via
/// consistent hashing (see [`crate::ids::ShardId::of_term`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ShardId(pub u16);

impl ShardId {
    /// Map a term hash onto one of `shard_count` shards (`H(term) mod S`). Kept
    /// deliberately simple and deterministic so every node agrees on placement
    /// without coordination.
    ///
    /// `shard_count` is a `u32` so the frozen mainnet count
    /// ([`crate::MAINNET_SHARD_COUNT`] = `2^16`) is representable, but every
    /// result is a valid `u16` shard id — the count is clamped to `2^16`.
    #[must_use]
    pub fn of_term(term: TermHash, shard_count: u32) -> Self {
        let count = u64::from(shard_count.clamp(1, u32::from(u16::MAX) + 1));
        Self((term.0 % count) as u16)
    }
}

impl fmt::Display for ShardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "shard:{}", self.0)
    }
}

/// A 64-bit hash of a normalized term, used for shard placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TermHash(pub u64);

impl TermHash {
    /// Hash a normalized term (already lowercased/stemmed by the indexer).
    #[must_use]
    pub fn of(normalized_term: &str) -> Self {
        let digest = blake3::hash(normalized_term.as_bytes());
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest.as_bytes()[..8]);
        Self(u64::from_le_bytes(bytes))
    }
}

impl fmt::Display for TermHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "term:{:016x}", self.0)
    }
}
