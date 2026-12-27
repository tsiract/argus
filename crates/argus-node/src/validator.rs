//! The live validator loop — one epoch's PoSt sweep, settled from a running node.
//!
//! This is the daemon's `TODO(consensus)` made real. A node carrying the
//! `validator` role runs a [`ValidatorLoop`] on an epoch ticker: each epoch it
//! sweeps every hoster it tracks with a Proof-of-Spacetime challenge
//! ([`PostLoop`]), credits the meters that verify, turns every failed sweep into
//! a [`Fault`], and calls [`EpochLoop::settle`] — so slashing is driven by a
//! *running* node, not only a library call.
//!
//! The hosters it polices are its [`ShardCommitment`]s — the node's view of
//! placement, which the request handlers populate as they learn who holds what.
//! With none yet the loop still runs: it settles each epoch clean, and starts
//! slashing the moment a placement arrives.

use argus_consensus::{EpochLoop, Fault, Settlement};
use argus_core::Result;
use argus_core::crypto::Hash;
use argus_core::time::Epoch;
use argus_net::PeerNetwork;
use argus_storage::{PostConfig, PostLoop, ShardCommitment};

/// A node's per-epoch validator loop: the economy it settles plus the hosters it
/// polices.
pub struct ValidatorLoop {
    economy: EpochLoop,
    commitments: Vec<ShardCommitment>,
    post: PostConfig,
}

impl ValidatorLoop {
    /// Wrap the `economy` this node settles, policing `commitments`.
    #[must_use]
    pub fn new(economy: EpochLoop, commitments: Vec<ShardCommitment>) -> Self {
        Self {
            economy,
            commitments,
            post: PostConfig::default(),
        }
    }

    /// The economy the loop drives (ledger + stakes).
    #[must_use]
    pub fn economy(&self) -> &EpochLoop {
        &self.economy
    }

    /// The epoch the next [`tick`](Self::tick) will settle.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.economy.epoch()
    }

    /// Run one epoch: sweep PoSt, credit the proofs, slash the faults, then
    /// settle and advance to the next epoch.
    ///
    /// # Errors
    /// Propagates a settlement (ledger mint) failure — in practice unreachable,
    /// as minting is bounded by the epoch emission.
    pub async fn tick<N: PeerNetwork>(&mut self, network: &N, seed: u64) -> Result<Settlement> {
        let epoch = self.economy.epoch();
        let outcome = PostLoop::new(network, self.post)
            .tick(epoch, seed, &self.commitments)
            .await;
        for (hoster, meter) in &outcome.proven {
            self.economy.record(*hoster, meter);
        }
        let faults: Vec<Fault> = outcome
            .faults
            .iter()
            .map(|fault| Fault::post_failed(fault.hoster, fault.shard))
            .collect();
        let settlement = self.economy.settle(&faults)?;
        self.economy.advance(Epoch(epoch.0 + 1));
        Ok(settlement)
    }
}

/// A per-epoch PoSt challenge seed derived from the epoch number.
///
/// Deterministic on purpose here, so a sweep is reproducible. Replacing it with
/// an **unpredictable** seed — so challenges cannot be precomputed — is P8's
/// epoch-seed-generation task; this is the loop's stand-in until then.
#[must_use]
pub fn epoch_seed(epoch: Epoch) -> u64 {
    let mut out = [0u8; 8];
    out.copy_from_slice(&Hash::of(&epoch.0.to_le_bytes()).0[..8]);
    u64::from_le_bytes(out)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use argus_core::ArgusError;
    use argus_core::config::BootstrapPhase;
    use argus_core::ids::{NodeId, ShardId};
    use argus_core::merkle::MerkleTree;
    use argus_core::wire::Challenge;
    use argus_econ::Obol;
    use argus_econ::meter::Rates;

    use super::*;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn shard_tree(leaves: u32) -> MerkleTree {
        MerkleTree::new((0..leaves).map(|i| Hash::of(&i.to_le_bytes())).collect())
    }

    fn commitment(
        hoster: NodeId,
        shard: ShardId,
        tree: &MerkleTree,
        bytes: u64,
    ) -> ShardCommitment {
        ShardCommitment {
            hoster,
            shard,
            root: tree.root(),
            leaves: tree.len() as u64,
            bytes,
        }
    }

    /// A genesis-phase economy at epoch zero — what a fresh validator settles.
    fn economy() -> EpochLoop {
        EpochLoop::new(Epoch::GENESIS, BootstrapPhase::Genesis, Rates::v1())
    }

    /// A network of hosters. Each holds a shard tree; the ones marked `deleted`
    /// answer with no openings, as if the block were gone.
    struct HosterNet {
        shards: BTreeMap<NodeId, MerkleTree>,
        deleted: BTreeSet<NodeId>,
    }

    impl HosterNet {
        fn new() -> Self {
            Self {
                shards: BTreeMap::new(),
                deleted: BTreeSet::new(),
            }
        }

        fn host(&mut self, peer: NodeId, tree: MerkleTree) {
            self.shards.insert(peer, tree);
        }

        fn host_who_deleted(&mut self, peer: NodeId, tree: MerkleTree) {
            self.shards.insert(peer, tree);
            self.deleted.insert(peer);
        }
    }

    impl PeerNetwork for HosterNet {
        async fn dial(&self, multiaddr: &str) -> Result<NodeId> {
            Ok(NodeId(Hash::of(multiaddr.as_bytes())))
        }

        async fn request(&self, peer: NodeId, request: &[u8]) -> Result<Vec<u8>> {
            let challenge: Challenge = serde_json::from_slice(request)
                .map_err(|err| ArgusError::Codec(err.to_string()))?;
            let Some(tree) = self.shards.get(&peer) else {
                return Err(ArgusError::UnknownPeer(peer));
            };
            let mut response = argus_storage::proofs::answer_storage_challenge(tree, &challenge);
            if self.deleted.contains(&peer) {
                response.openings.clear();
            }
            serde_json::to_vec(&response).map_err(|err| ArgusError::Codec(err.to_string()))
        }

        async fn broadcast(&self, _topic: &str, _message: &[u8]) -> Result<()> {
            Ok(())
        }

        fn peers(&self) -> Vec<NodeId> {
            self.shards.keys().copied().collect()
        }
    }

    #[tokio::test]
    async fn a_failed_post_sweep_is_detected_and_slashed() {
        let honest = node(1);
        let cheat = node(2);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        net.host(honest, tree.clone());
        net.host_who_deleted(cheat, tree.clone());

        let commitments = vec![
            commitment(honest, shard, &tree, 4096),
            commitment(cheat, shard, &tree, 4096),
        ];
        let mut economy = economy();
        economy.stake(honest, Obol::from_obol(10)).unwrap();
        economy.stake(cheat, Obol::from_obol(10)).unwrap();
        let mut loop_ = ValidatorLoop::new(economy, commitments);

        let settlement = loop_.tick(&net, epoch_seed(Epoch::GENESIS)).await.unwrap();

        // The honest hoster is paid its storage meter...
        assert_eq!(settlement.credit(&honest), Obol(4096));
        // ...the deleter loses its whole stake to the slash...
        assert_eq!(settlement.slashed(&cheat), Obol::from_obol(10));
        assert_eq!(loop_.economy().stakes().of(&cheat), Obol::ZERO);
        // ...and the loop advanced to the next epoch.
        assert_eq!(loop_.epoch(), Epoch(1));
    }

    #[tokio::test]
    async fn a_clean_epoch_settles_with_no_slash() {
        let hoster = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);
        let mut net = HosterNet::new();
        net.host(hoster, tree.clone());

        let mut loop_ = ValidatorLoop::new(economy(), vec![commitment(hoster, shard, &tree, 2048)]);
        let settlement = loop_.tick(&net, 1).await.unwrap();
        assert!(settlement.slashes().is_empty());
        assert_eq!(settlement.credit(&hoster), Obol(2048));
    }

    #[tokio::test]
    async fn an_empty_loop_still_settles_and_advances() {
        let net = HosterNet::new();
        let mut loop_ = ValidatorLoop::new(economy(), Vec::new());
        let settlement = loop_.tick(&net, 0).await.unwrap();
        assert_eq!(settlement.issued(), Obol::ZERO);
        assert_eq!(loop_.epoch(), Epoch(1));
    }

    #[test]
    fn the_epoch_seed_changes_with_the_epoch() {
        assert_ne!(epoch_seed(Epoch(1)), epoch_seed(Epoch(2)));
    }
}
