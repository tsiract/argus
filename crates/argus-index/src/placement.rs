//! Sharding placement: which hosters custody which shards.
//!
//! [`crate::ShardMap`] answers "which shard does this term live in?" — a pure
//! function every node computes identically. This module answers the sibling
//! question: **who** holds that shard, so a shard's committed root has a known
//! custodian that can be challenged (PoSt) and, if it lies, slashed.
//!
//! Placement is derived from a peer directory by **rendezvous hashing**: for
//! each shard every candidate hoster is scored against `(shard, hoster)`, and
//! the top `replicas` become custodians. This is deterministic (every node
//! agrees), stable (joining or leaving a hoster reshuffles only the shards it
//! wins, not the whole ring), and needs no coordinator.
//!
//! The resulting assignment is [`ShardPlacement`], which serializes to JSON so
//! it survives restarts — a node reloads the same custodians it committed to.

use std::collections::BTreeMap;
use std::path::Path;

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::{ArgusError, Result};
use argus_net::PeerDirectory;
use serde::{Deserialize, Serialize};

/// Default number of custodians holding each shard.
///
/// Three means a shard survives one custodian going dark for a routine restart
/// while still concentrating proof duties on a small, challengeable set.
pub const DEFAULT_REPLICAS_PER_SHARD: usize = 3;

/// A deterministic, persistable assignment of shards to their custodians.
#[derive(Clone, Debug, Default)]
pub struct ShardPlacement {
    shard_count: u32,
    custodians: BTreeMap<ShardId, Vec<NodeId>>,
}

/// On-disk JSON shape. `ShardId` is written as a bare integer so the map stays
/// valid JSON (object keys must be strings).
#[derive(Serialize, Deserialize)]
struct PlacementFile {
    shard_count: u32,
    entries: Vec<(u16, Vec<NodeId>)>,
}

impl ShardPlacement {
    /// Place `shard_count` shards across `hosters`, giving each shard
    /// `replicas` custodians (at most as many as there are distinct hosters).
    ///
    /// The assignment is deterministic and independent of the input order, so
    /// two nodes that know the same hoster set derive the same placement.
    #[must_use]
    pub fn assign(shard_count: u32, hosters: &[NodeId], replicas: usize) -> Self {
        let mut distinct: Vec<NodeId> = Vec::new();
        for &hoster in hosters {
            if !distinct.contains(&hoster) {
                distinct.push(hoster);
            }
        }
        let replicas = replicas.max(1);
        let count = shard_count.max(1);
        let mut custodians = BTreeMap::new();
        for i in 0..count {
            let shard = ShardId(i as u16);
            let mut ranked = distinct.clone();
            ranked.sort_by(|a, b| score(shard, b).cmp(&score(shard, a)).then_with(|| a.cmp(b)));
            ranked.truncate(replicas);
            if !ranked.is_empty() {
                custodians.insert(shard, ranked);
            }
        }
        Self {
            shard_count: count,
            custodians,
        }
    }

    /// Place every shard over the peers a [`PeerDirectory`] already knows.
    #[must_use]
    pub fn from_directory(directory: &PeerDirectory, shard_count: u32, replicas: usize) -> Self {
        Self::assign(shard_count, directory.all(), replicas)
    }

    /// Populate `directory` so the query path sees the same assignment: each
    /// custodian is announced as a provider for the shards it holds.
    pub fn install_into(&self, directory: &mut PeerDirectory) {
        for (shard, nodes) in &self.custodians {
            for &node in nodes {
                directory.announce(*shard, node);
            }
        }
    }

    /// The shard count this placement was built over.
    #[must_use]
    pub const fn shard_count(&self) -> u32 {
        self.shard_count
    }

    /// The custodians of `shard`, most-preferred first; empty if unassigned.
    #[must_use]
    pub fn custodians(&self, shard: ShardId) -> &[NodeId] {
        self.custodians.get(&shard).map_or(&[], Vec::as_slice)
    }

    /// Whether `shard` has at least one custodian.
    #[must_use]
    pub fn is_assigned(&self, shard: ShardId) -> bool {
        self.custodians.contains_key(&shard)
    }

    /// Number of shards with custodians.
    #[must_use]
    pub fn len(&self) -> usize {
        self.custodians.len()
    }

    /// Whether no shard is assigned (e.g. no hosters were known).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.custodians.is_empty()
    }

    /// Serialize to JSON bytes for persistence.
    ///
    /// # Errors
    /// [`ArgusError::Codec`] if serialization fails.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let file = PlacementFile {
            shard_count: self.shard_count,
            entries: self
                .custodians
                .iter()
                .map(|(shard, nodes)| (shard.0, nodes.clone()))
                .collect(),
        };
        serde_json::to_vec(&file).map_err(|err| ArgusError::Codec(err.to_string()))
    }

    /// Parse a placement from JSON bytes.
    ///
    /// # Errors
    /// [`ArgusError::Codec`] if the bytes are not a valid placement.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let file: PlacementFile =
            serde_json::from_slice(bytes).map_err(|err| ArgusError::Codec(err.to_string()))?;
        let custodians = file
            .entries
            .into_iter()
            .map(|(shard, nodes)| (ShardId(shard), nodes))
            .collect();
        Ok(Self {
            shard_count: file.shard_count,
            custodians,
        })
    }

    /// Write the placement to `path`, creating the file if needed.
    ///
    /// # Errors
    /// [`ArgusError::Io`] on write failure, [`ArgusError::Codec`] on encode.
    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.to_bytes()?)?;
        Ok(())
    }

    /// Load a placement previously written by [`save`](Self::save).
    ///
    /// # Errors
    /// [`ArgusError::Io`] if the file cannot be read, [`ArgusError::Codec`] if
    /// its contents are not a valid placement.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }
}

/// Rendezvous score of `hoster` for `shard`: a hash over both, so the ranking
/// depends on the pair — the property that keeps placement stable under churn.
fn score(shard: ShardId, hoster: &NodeId) -> Hash {
    let mut buf = [0u8; 34];
    buf[..2].copy_from_slice(&shard.0.to_le_bytes());
    buf[2..].copy_from_slice(&hoster.0.0);
    Hash::of(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn hosters(n: u8) -> Vec<NodeId> {
        (1..=n).map(node).collect()
    }

    #[test]
    fn assignment_is_deterministic_and_order_independent() {
        let a = ShardPlacement::assign(16, &hosters(8), 3);
        let mut reversed = hosters(8);
        reversed.reverse();
        let b = ShardPlacement::assign(16, &reversed, 3);
        for i in 0..16 {
            assert_eq!(a.custodians(ShardId(i)), b.custodians(ShardId(i)));
        }
    }

    #[test]
    fn each_shard_gets_distinct_custodians_up_to_the_replica_cap() {
        let placement = ShardPlacement::assign(8, &hosters(10), 3);
        for i in 0..8 {
            let custodians = placement.custodians(ShardId(i));
            assert_eq!(custodians.len(), 3);
            let distinct: std::collections::BTreeSet<_> = custodians.iter().collect();
            assert_eq!(distinct.len(), 3, "custodians must be distinct");
        }
    }

    #[test]
    fn replicas_are_capped_by_the_hoster_count() {
        let placement = ShardPlacement::assign(4, &hosters(2), 5);
        for i in 0..4 {
            assert_eq!(placement.custodians(ShardId(i)).len(), 2);
        }
    }

    #[test]
    fn joining_a_hoster_leaves_most_shards_untouched() {
        // Rendezvous hashing is stable: adding one peer should only reclaim the
        // shards it actually wins, not renumber the whole ring.
        let before = ShardPlacement::assign(64, &hosters(10), 1);
        let mut more = hosters(10);
        more.push(node(99));
        let after = ShardPlacement::assign(64, &more, 1);
        let changed = (0..64)
            .filter(|&i| before.custodians(ShardId(i)) != after.custodians(ShardId(i)))
            .count();
        // ~1/11 of 64 shards is expected; allow generous slack for hash luck.
        assert!(changed < 20, "too many shards moved: {changed}");
    }

    #[test]
    fn round_trips_through_json_and_disk() {
        let placement = ShardPlacement::assign(12, &hosters(6), 2);
        let bytes = placement.to_bytes().expect("encode");
        let decoded = ShardPlacement::from_bytes(&bytes).expect("decode");
        assert_eq!(decoded.shard_count(), placement.shard_count());
        for i in 0..12 {
            assert_eq!(
                decoded.custodians(ShardId(i)),
                placement.custodians(ShardId(i))
            );
        }

        let path =
            std::env::temp_dir().join(format!("argus-placement-{}.json", std::process::id()));
        placement.save(&path).expect("save");
        let loaded = ShardPlacement::load(&path).expect("load");
        assert_eq!(loaded.len(), placement.len());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn installs_into_a_directory_and_reads_back() {
        let mut dir = PeerDirectory::new();
        for hoster in hosters(6) {
            dir.announce(ShardId(0), hoster);
        }
        let placement = ShardPlacement::from_directory(&dir, 8, 3);

        let mut target = PeerDirectory::new();
        placement.install_into(&mut target);
        for i in 0..8 {
            assert_eq!(
                target.providers(ShardId(i)),
                placement.custodians(ShardId(i)),
                "directory mirrors the placement for shard {i}",
            );
        }
    }

    #[test]
    fn no_hosters_yields_an_empty_placement() {
        let placement = ShardPlacement::assign(16, &[], 3);
        assert!(placement.is_empty());
        assert!(!placement.is_assigned(ShardId(0)));
        assert_eq!(placement.custodians(ShardId(0)), &[]);
    }
}
