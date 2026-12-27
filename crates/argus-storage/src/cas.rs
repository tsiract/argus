//! Content-addressed storage (CAS).
//!
//! Reference in-memory implementation. A production node swaps the `BTreeMap`
//! for a disk-backed blob store (e.g. content-addressed files under
//! `data/blobs/<shard>/<hash>`), but the contract is identical: **reads are
//! verified against the requested hash**, so no responder can return a
//! substituted payload undetected.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::{ArgusError, Result};

/// A store keyed by content hash.
#[derive(Default)]
pub struct ContentStore {
    blobs: BTreeMap<Hash, Vec<u8>>,
}

impl ContentStore {
    /// Create an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Store `bytes`, returning the hash that now names them.
    ///
    /// Storing the same bytes twice is a no-op (deduplication falls out of
    /// content addressing for free).
    pub fn put(&mut self, bytes: &[u8]) -> Hash {
        let hash = Hash::of(bytes);
        self.blobs.entry(hash).or_insert_with(|| bytes.to_vec());
        hash
    }

    /// Retrieve bytes by hash, **verifying** the hash on the way out.
    ///
    /// # Errors
    /// [`ArgusError::UnknownDocument`]-style miss returns
    /// [`ArgusError::HashMismatch`] only if a stored blob fails verification
    /// (i.e. on-disk corruption); an absent hash is a plain `None`.
    pub fn get(&self, hash: &Hash) -> Result<Option<&[u8]>> {
        match self.blobs.get(hash) {
            None => Ok(None),
            Some(bytes) => {
                let actual = Hash::of(bytes);
                if actual != *hash {
                    return Err(ArgusError::HashMismatch {
                        expected: hash.to_string(),
                        actual: actual.to_string(),
                    });
                }
                Ok(Some(bytes))
            }
        }
    }

    /// Number of distinct blobs held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.blobs.len()
    }

    /// Whether the store is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.blobs.is_empty()
    }

    /// Total bytes held.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.blobs.values().map(|b| b.len() as u64).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_dedups() {
        let mut store = ContentStore::new();
        let h1 = store.put(b"hello world");
        let h2 = store.put(b"hello world");
        assert_eq!(h1, h2);
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(&h1).unwrap(), Some(b"hello world".as_slice()));
    }
}
