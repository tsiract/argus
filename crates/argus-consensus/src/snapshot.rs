//! Snapshot building: fold per-shard roots into one committed digest per epoch.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::merkle::MerkleTree;
use argus_core::time::Epoch;
use argus_core::wire::SnapshotCommit;
use argus_index::EpochIndex;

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

    /// Record (or replace) every committed shard root in `roots`.
    pub fn set_shards(&mut self, roots: BTreeMap<ShardId, Hash>) {
        self.shards.extend(roots);
    }

    /// Roll an epoch index's per-shard roots into this snapshot.
    ///
    /// Called at each epoch close: the index commits `term -> postings` per
    /// shard, and this folds every shard root into the epoch's snapshot root so
    /// a hoster's returned postings can be verified against what was committed.
    pub fn absorb(&mut self, index: &EpochIndex) {
        self.set_shards(index.shard_roots());
    }

    /// The snapshot's index root: a Merkle root over all shard roots.
    #[must_use]
    pub fn root(&self) -> Hash {
        let leaves: Vec<Hash> = self.shards.values().copied().collect();
        MerkleTree::new(leaves).root()
    }

    /// Finalize into a [`SnapshotCommit`] binding this epoch's `index_root`
    /// (this builder's [`root`](Self::root)) to the epoch's `stake_root` and
    /// `settlement_root`, carrying `signatures`.
    #[must_use]
    pub fn finalize(
        self,
        stake_root: Hash,
        settlement_root: Hash,
        signatures: Vec<(NodeId, Vec<u8>)>,
    ) -> SnapshotCommit {
        SnapshotCommit {
            epoch: self.epoch,
            index_root: self.root(),
            stake_root,
            settlement_root,
            signatures,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::ids::{DocId, TermHash};
    use argus_index::forward::DocRecord;
    use argus_index::{EpochIndex, IndexUpdate, UpdateMode};

    fn record(url: &str, terms: &[&str]) -> DocRecord {
        DocRecord {
            doc_id: DocId::new(),
            source_url: url.to_owned(),
            content_hash: Hash::of(url.as_bytes()),
            fetched_at_unix: 0,
            terms: terms
                .iter()
                .enumerate()
                .map(|(i, t)| (TermHash::of(t), vec![i as u32]))
                .collect(),
            links: Vec::new(),
        }
    }

    #[test]
    fn absorb_rolls_every_shard_root_into_the_snapshot() {
        let mut index = EpochIndex::new(Epoch(4), UpdateMode::Continuous, 4);
        index.stage(IndexUpdate::Put(Box::new(record("https://a", &["rust"]))));
        index.stage(IndexUpdate::Put(Box::new(record("https://b", &["search"]))));

        let empty_root = SnapshotBuilder::new(Epoch(4)).root();
        let mut builder = SnapshotBuilder::new(Epoch(4));
        builder.absorb(&index);
        assert_ne!(builder.root(), empty_root, "absorbing changes the root");

        // The fold equals a builder fed the same shard roots directly.
        let mut direct = SnapshotBuilder::new(Epoch(4));
        direct.set_shards(index.shard_roots());
        assert_eq!(builder.root(), direct.root());
    }

    #[test]
    fn empty_index_produces_the_empty_snapshot_root() {
        let index = EpochIndex::new(Epoch(0), UpdateMode::BatchAtClose, 8);
        let mut builder = SnapshotBuilder::new(Epoch(0));
        builder.absorb(&index);
        assert_eq!(builder.root(), SnapshotBuilder::new(Epoch(0)).root());
    }
}
