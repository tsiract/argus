//! Adversarial end-to-end test of the `Proof-of-*` family — the Phase-02
//! **definition of done**.
//!
//! One hoster cheats in three independent ways and must be caught **three
//! times**, each as its own provable fault, while an honest hoster answering
//! under simulated latency is never faulted. The three cheats land in three
//! different detectors, exactly as the protocol intends:
//!
//! | Cheat | Detector | Fault |
//! |-------|----------|-------|
//! | deletes a stored block | PoSt sweep ([`PostLoop`]) | `PostFault` |
//! | returns a wrong hash | PoR settlement ([`RetrievalBook`]) | `RetrievalFault::HashMismatch` |
//! | shares one replica tag | PoRep sealing (`detect_shared_tag`) | `SharedTagFault` |
//!
//! The stake penalty itself is executed by the epoch loop in Phase 05
//! (`plans/05-phase-consensus-econ.md`); this layer proves the fault so that the
//! penalty is *objective* rather than discretionary.

use std::collections::BTreeMap;
use std::time::Duration;

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::merkle::MerkleTree;
use argus_core::time::Epoch;
use argus_core::wire::{Challenge, Receipt};
use argus_core::{ArgusError, Result};
use argus_net::PeerNetwork;
use argus_storage::por::{RetrievalBook, RetrievalFault, RetrievalOutcome};
use argus_storage::post::{PostConfig, PostLoop, ShardCommitment};
use argus_storage::seal::{Seal, detect_shared_tag};

fn node(n: u8) -> NodeId {
    NodeId(Hash([n; 32]))
}

fn shard_tree(leaves: u32) -> MerkleTree {
    MerkleTree::new((0..leaves).map(|i| Hash::of(&i.to_le_bytes())).collect())
}

fn commitment(hoster: NodeId, shard: ShardId, tree: &MerkleTree, bytes: u64) -> ShardCommitment {
    ShardCommitment {
        hoster,
        shard,
        root: tree.root(),
        leaves: tree.len() as u64,
        bytes,
    }
}

/// How a simulated hoster behaves when challenged for storage.
#[derive(Clone, Copy)]
enum Mode {
    /// Answers truthfully (after the link's latency).
    Honest,
    /// Has deleted the block and returns no openings.
    Deleted,
}

/// A network whose peers hold shard trees. Every reply is delayed by `latency`,
/// simulating a real link: an honest peer must still settle inside the sweep's
/// deadline, so latency alone never produces a false positive.
struct AdvNet {
    trees: BTreeMap<NodeId, MerkleTree>,
    modes: BTreeMap<NodeId, Mode>,
    latency: Duration,
}

impl AdvNet {
    fn new(latency: Duration) -> Self {
        Self {
            trees: BTreeMap::new(),
            modes: BTreeMap::new(),
            latency,
        }
    }

    fn host(&mut self, peer: NodeId, tree: MerkleTree, mode: Mode) {
        self.trees.insert(peer, tree);
        self.modes.insert(peer, mode);
    }
}

impl PeerNetwork for AdvNet {
    async fn dial(&self, multiaddr: &str) -> Result<NodeId> {
        Ok(NodeId(Hash::of(multiaddr.as_bytes())))
    }

    async fn request(&self, peer: NodeId, request: &[u8]) -> Result<Vec<u8>> {
        let challenge: Challenge =
            serde_json::from_slice(request).map_err(|err| ArgusError::Codec(err.to_string()))?;
        let Some(tree) = self.trees.get(&peer) else {
            return Err(ArgusError::UnknownPeer(peer));
        };
        tokio::time::sleep(self.latency).await;
        let mut response = argus_storage::proofs::answer_storage_challenge(tree, &challenge);
        if matches!(self.modes.get(&peer), Some(Mode::Deleted)) {
            response.openings.clear();
        }
        serde_json::to_vec(&response).map_err(|err| ArgusError::Codec(err.to_string()))
    }

    async fn broadcast(&self, _topic: &str, _message: &[u8]) -> Result<()> {
        Ok(())
    }

    fn peers(&self) -> Vec<NodeId> {
        self.trees.keys().copied().collect()
    }
}

#[tokio::test]
async fn a_hoster_that_lies_three_ways_is_caught_three_times() {
    let honest = node(1);
    let cheat = node(2);
    let consumer = node(9);
    let shard = ShardId(0);
    let tree = shard_tree(64);
    let blob = b"the content the consumer asked for";

    // --- (1) PoSt: the cheat deleted its block; the honest hoster must still
    //         prove storage under latency. ---
    let mut net = AdvNet::new(Duration::from_millis(25));
    net.host(honest, tree.clone(), Mode::Honest);
    net.host(cheat, tree.clone(), Mode::Deleted);

    let commits = vec![
        commitment(honest, shard, &tree, 4096),
        commitment(cheat, shard, &tree, 4096),
    ];
    let sweep = PostLoop::new(
        &net,
        PostConfig {
            sample: 8,
            timeout: Duration::from_millis(500),
        },
    )
    .tick(Epoch(1), 7, &commits)
    .await;

    // Caught once: the deleter is faulted...
    assert_eq!(sweep.challenged, 2);
    assert_eq!(sweep.faults.len(), 1, "only the deleter is faulted");
    assert_eq!(sweep.faults[0].hoster, cheat);
    // ...and no false positive: the honest hoster is paid.
    assert_eq!(sweep.proven.len(), 1, "honest hoster must be paid");

    // --- (2) PoR: the cheat returns a wrong hash for the retrieval. ---
    let mut book = RetrievalBook::new();
    let receipt = Receipt {
        responder: cheat,
        requester: consumer,
        nonce: 1,
        epoch: Epoch(1),
        units: blob.len() as u64,
        signature: Vec::new(),
    };
    let settled = book.confirm(Hash::of(blob), b"wrong bytes entirely", &receipt);
    assert!(
        matches!(
            settled,
            RetrievalOutcome::Fault(RetrievalFault::HashMismatch)
        ),
        "a wrong hash must be a fault, got {settled:?}"
    );
    assert!(book.is_empty(), "a faulted retrieval is never paid");

    // --- (3) PoRep: the cheat stores one copy but claims two replicas. ---
    let sealed = Hash::of(blob);
    let replica0 = Seal::derive(sealed, 0, cheat);
    let forged = Seal {
        replica: 1,
        ..replica0
    };
    let shared = detect_shared_tag(&[replica0, forged]).expect("shared tag must be caught");
    assert_eq!(shared.hoster, cheat);
    assert_eq!(shared.commitment, sealed);
    assert_eq!(shared.replicas, (0, 1));
}
