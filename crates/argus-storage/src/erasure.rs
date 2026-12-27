//! Erasure coding: turning one blob into `data + parity` shards.
//!
//! Reed-Solomon over GF(2^8) in production; this module defines the contract
//! and a trivial XOR parity that is correct (if weak) for the skeleton.
//! With `parity = p` shards, the blob survives the loss of any `p` shards,
//! and storage proofs are run per-shard so each hoster proves only its slice.

use argus_core::crypto::Hash;

/// Erasure layout.
#[derive(Clone, Copy, Debug)]
pub struct ErasureConfig {
    /// Number of data shards (the blob split into this many pieces).
    pub data_shards: usize,
    /// Number of parity shards (redundancy).
    pub parity_shards: usize,
}

impl Default for ErasureConfig {
    fn default() -> Self {
        // 10+4 => survives any 4 lost hosters; ~40% overhead. Tuned so a
        // 15-hoster committee still recovers if a quarter go dark at once.
        Self {
            data_shards: 10,
            parity_shards: 4,
        }
    }
}

impl ErasureConfig {
    /// Total shards produced.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.data_shards + self.parity_shards
    }
}

/// Split `data` into `data_shards` equal pieces (last piece padded).
#[must_use]
pub fn split_even(data: &[u8], shards: usize) -> Vec<Vec<u8>> {
    if shards == 0 {
        return Vec::new();
    }
    let size = data.len().div_ceil(shards);
    let mut out: Vec<Vec<u8>> = data.chunks(size.max(1)).map(<[u8]>::to_vec).collect();
    out.resize(shards, Vec::new());
    out
}

/// Compute a single XOR parity shard across all data shards.
///
/// Placeholder for real Reed-Solomon: adequate to demonstrate the shape, not
/// yet adequate to survive `parity_shards > 1` independent losses.
#[must_use]
pub fn xor_parity(data_shards: &[Vec<u8>]) -> Vec<u8> {
    let len = data_shards.iter().map(Vec::len).max().unwrap_or(0);
    let mut parity = vec![0u8; len];
    for shard in data_shards {
        for (i, byte) in shard.iter().enumerate() {
            parity[i] ^= byte;
        }
    }
    parity
}

/// Hash each shard, for committing into a Merkle root.
#[must_use]
pub fn shard_hashes(shards: &[Vec<u8>]) -> Vec<Hash> {
    shards.iter().map(|s| Hash::of(s)).collect()
}
