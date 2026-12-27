//! Snapshot building: fold per-shard roots into one committed digest per epoch.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::merkle::MerkleTree;
use argus_core::time::Epoch;
use argus_core::wire::SnapshotCommit;

/// Accumulates shard commitments, then folds them into a single root.
#[derive(Clone, Debug)]
pub struct SnapshotBuilder {
    epoch: Epoch,
    shards: BTreeMap<ShardId, Hash>,
}

impl SnapshotBuilder {
    /// Start building the snapshot for `epoch`.
    #[must_use]
    pub fn new(epoch: Epoch) -> Self {
        Self {
            epoch,
            shards: BTreeMap::new(),
        }
    }

    /// Record (or replace) the committed root for `shard`.
    pub fn set_shard(&mut self, shard: ShardId, root: Hash) {
        self.shards.insert(shard, root);
    }

    /// The snapshot root: a Merkle root over all shard roots.
    #[must_use]
    pub fn root(&self) -> Hash {
        let leaves: Vec<Hash> = self.shards.values().copied().collect();
        MerkleTree::new(leaves).root()
    }

    /// Finalize into a [`SnapshotCommit`] carrying `signatures`.
    #[must_use]
    pub fn finalize(self, signatures: Vec<(NodeId, Vec<u8>)>) -> SnapshotCommit {
        SnapshotCommit {
            root: self.root(),
            epoch: self.epoch,
            shards: self.shards.len() as u32,
            signatures,
        }
    }
}
