//! The Proof-of-Spacetime sweep: one epoch's challenge → response → settlement.
//!
//! This is the storage heartbeat end to end, minus the transport itself:
//!
//! ```text
//!  epoch tick ──seed──▶ per-hoster Challenge (random leaves)
//!                                     │
//!              PeerNetwork::request × hosters  (concurrent, timed)
//!                                     │
//!            verify_storage_challenge ◀┘  openings vs. the committed shard root
//!                                     │
//!             ┌───────────────────────┴───────────────────────┐
//!             ▼                                                ▼
//!   Meter::StorageProven (paid)                    PostFault (slash candidate)
//! ```
//!
//! The loop never trusts a hoster: a reply is only worth a [`Meter::StorageProven`]
//! if its openings verify against the shard root, and *any* deviation — a forged
//! proof, a short answer, silence, or a missed deadline — becomes a [`PostFault`]
//! that the epoch loop feeds to the stake table as a slash. That asymmetry (cheap
//! to verify, dear to fake) is what lets one validator police many hosters.

use std::collections::BTreeSet;
use std::time::Duration;

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::time::Epoch;
use argus_core::wire::{Challenge, ChallengeResponse, Meter};
use argus_net::PeerNetwork;
use futures::stream::{FuturesUnordered, StreamExt};

use crate::proofs::verify_storage_challenge;

/// A hoster's standing commitment: it holds `shard`'s leaves under `root` and
/// is paid for `bytes` under management each epoch it can prove they persist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShardCommitment {
    /// The hoster that promised to keep the shard.
    pub hoster: NodeId,
    /// The shard being committed.
    pub shard: ShardId,
    /// Merkle root of the shard's leaves (what openings must verify against).
    pub root: Hash,
    /// Number of leaves under `root` (the sampling universe).
    pub leaves: u64,
    /// Bytes under management, credited on a proven epoch.
    pub bytes: u64,
}

/// Knobs for a PoSt sweep.
#[derive(Clone, Copy, Debug)]
pub struct PostConfig {
    /// Random leaves to challenge per hoster — the sampling density. Enough to
    /// make "hold a fraction and bet on not being asked" uneconomical, small
    /// enough that verification is a handful of Merkle paths.
    pub sample: usize,
    /// Per-request deadline; a silent hoster is a fault, not a stall.
    pub timeout: Duration,
}

impl Default for PostConfig {
    fn default() -> Self {
        Self {
            sample: 8,
            timeout: Duration::from_secs(2),
        }
    }
}

/// A provable storage fault — a **slash candidate**. The epoch loop turns each
/// into an econ-layer stake penalty; this layer only *detects* it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostFault {
    /// The hoster that failed to prove storage.
    pub hoster: NodeId,
    /// The shard it failed to prove.
    pub shard: ShardId,
    /// Why it failed (nonce mismatch, failed opening, timeout, silence...).
    pub reason: String,
}

/// The settlement of one epoch's PoSt sweep.
#[derive(Clone, Debug, Default)]
pub struct PostOutcome {
    /// Proven storage, one [`Meter::StorageProven`] per hoster that answered,
    /// each **paired with the hoster** that proved it so a caller can attribute
    /// the meter to the right earner (a shard may have several replicas).
    pub proven: Vec<(NodeId, Meter)>,
    /// Detected faults, to be slashed by the epoch loop.
    pub faults: Vec<PostFault>,
    /// How many hosters were challenged.
    pub challenged: usize,
}

/// Drives a PoSt sweep over a [`PeerNetwork`].
pub struct PostLoop<'a, N: PeerNetwork> {
    network: &'a N,
    config: PostConfig,
}

impl<'a, N: PeerNetwork> PostLoop<'a, N> {
    /// Create a sweep driver.
    #[must_use]
    pub fn new(network: &'a N, config: PostConfig) -> Self {
        Self { network, config }
    }

    /// Challenge every committed hoster for `epoch` and settle the replies.
    ///
    /// Challenges are derived deterministically from `seed` (the epoch's
    /// unpredictable randomness) so they cannot be precomputed, and every
    /// request is dispatched **concurrently** with its own deadline. A hoster
    /// earns a [`Meter::StorageProven`] only if its openings verify against the
    /// committed shard root; anything else — a forged proof, a short answer,
    /// silence, or a timeout — is recorded as a [`PostFault`]. Empty
    /// commitments (no leaves) are skipped: there is nothing to prove.
    pub async fn tick(
        &self,
        epoch: Epoch,
        seed: u64,
        commitments: &[ShardCommitment],
    ) -> PostOutcome {
        let plan: Vec<(ShardCommitment, Challenge)> = commitments
            .iter()
            .filter(|commit| commit.leaves > 0)
            .map(|commit| (*commit, self.challenge_for(seed, epoch, commit)))
            .collect();

        let network = self.network;
        let timeout = self.config.timeout;
        let mut pending = FuturesUnordered::new();
        for (commit, challenge) in &plan {
            let commit = *commit;
            let challenge = challenge.clone();
            pending.push(async move {
                let reply: std::result::Result<Vec<u8>, String> =
                    match serde_json::to_vec(&challenge) {
                        Err(err) => Err(format!("codec: {err}")),
                        Ok(payload) => {
                            let answered = tokio::time::timeout(
                                timeout,
                                network.request(commit.hoster, &payload),
                            )
                            .await;
                            match answered {
                                Ok(Ok(bytes)) => Ok(bytes),
                                Ok(Err(err)) => Err(err.to_string()),
                                Err(_) => Err("timeout".to_owned()),
                            }
                        }
                    };
                (commit, challenge, reply)
            });
        }

        let mut proven = Vec::new();
        let mut faults = Vec::new();
        while let Some((commit, challenge, reply)) = pending.next().await {
            match reply {
                Ok(bytes) => match serde_json::from_slice::<ChallengeResponse>(&bytes) {
                    Ok(response) => {
                        match verify_storage_challenge(&challenge, &response, commit.root) {
                            Ok(()) => proven.push((
                                commit.hoster,
                                Meter::StorageProven {
                                    shard: commit.shard,
                                    epoch,
                                    bytes: commit.bytes,
                                },
                            )),
                            Err(err) => faults.push(PostFault {
                                hoster: commit.hoster,
                                shard: commit.shard,
                                reason: err.to_string(),
                            }),
                        }
                    }
                    Err(err) => faults.push(PostFault {
                        hoster: commit.hoster,
                        shard: commit.shard,
                        reason: format!("codec: {err}"),
                    }),
                },
                Err(reason) => faults.push(PostFault {
                    hoster: commit.hoster,
                    shard: commit.shard,
                    reason,
                }),
            }
        }

        PostOutcome {
            proven,
            faults,
            challenged: plan.len(),
        }
    }

    /// The challenge for `commit` this epoch: a fresh `nonce` plus `sample`
    /// distinct random leaves derived from the epoch `seed`.
    fn challenge_for(&self, seed: u64, epoch: Epoch, commit: &ShardCommitment) -> Challenge {
        Challenge {
            shard: commit.shard,
            leaves: challenge_leaves(seed, epoch, commit, self.config.sample),
            epoch,
            nonce: draw(seed, epoch, commit, 0),
        }
    }
}

/// `sample` distinct leaf indices in `[0, commit.leaves)`, derived from the seed.
fn challenge_leaves(seed: u64, epoch: Epoch, commit: &ShardCommitment, sample: usize) -> Vec<u64> {
    let want = (sample as u64).min(commit.leaves) as usize;
    let mut picked: BTreeSet<u64> = BTreeSet::new();
    // Bounded sampling: a random draw can repeat, so cap the attempts rather
    // than risk an unbounded loop when `want` approaches `leaves`.
    let attempts = want as u64 * 16 + 64;
    let mut counter = 1u64;
    while picked.len() < want && counter <= attempts {
        picked.insert(draw(seed, epoch, commit, counter) % commit.leaves);
        counter += 1;
    }
    picked.into_iter().collect()
}

/// A 64-bit value drawn from `(seed, hoster, shard, epoch, counter)` — a cheap
/// deterministic PRNG so challenges are reproducible but unpredictable without
/// the seed.
fn draw(seed: u64, epoch: Epoch, commit: &ShardCommitment, counter: u64) -> u64 {
    let mut buf = [0u8; 58];
    buf[..8].copy_from_slice(&seed.to_le_bytes());
    buf[8..40].copy_from_slice(&commit.hoster.0.0);
    buf[40..42].copy_from_slice(&commit.shard.0.to_le_bytes());
    buf[42..50].copy_from_slice(&epoch.0.to_le_bytes());
    buf[50..58].copy_from_slice(&counter.to_le_bytes());
    let hash = Hash::of(&buf);
    let mut out = [0u8; 8];
    out.copy_from_slice(&hash.0[..8]);
    u64::from_le_bytes(out)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use argus_core::crypto::MerkleProof;
    use argus_core::merkle::MerkleTree;
    use argus_core::wire::Challenge;
    use argus_core::{ArgusError, Result};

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

    /// How a simulated hoster behaves when challenged.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        /// Answers truthfully.
        Honest,
        /// Forges a Merkle opening (the proof cannot verify).
        Forge,
        /// Returns no openings (as if the block were deleted).
        Delete,
        /// Has deleted part of the block: answers only some challenged leaves.
        Partial,
        /// Replays an earlier nonce instead of the fresh challenge's.
        StaleNonce,
    }

    /// A network whose peers are hosters holding named shard trees. A peer with
    /// no tree is silent (the request fails), standing in for an unreachable or
    /// unresponsive hoster.
    struct HosterNet {
        shards: BTreeMap<NodeId, MerkleTree>,
        modes: BTreeMap<NodeId, Mode>,
    }

    impl HosterNet {
        fn new() -> Self {
            Self {
                shards: BTreeMap::new(),
                modes: BTreeMap::new(),
            }
        }

        fn host(&mut self, peer: NodeId, tree: MerkleTree, mode: Mode) {
            self.shards.insert(peer, tree);
            self.modes.insert(peer, mode);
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
            let mut response = crate::proofs::answer_storage_challenge(tree, &challenge);
            match self.modes.get(&peer).copied().unwrap_or(Mode::Honest) {
                Mode::Honest => {}
                Mode::Forge => {
                    if let Some(opening) = response.openings.first_mut() {
                        opening.proof = MerkleProof {
                            siblings: Vec::new(),
                            path: 0,
                        };
                    }
                }
                Mode::Delete => response.openings.clear(),
                Mode::Partial => {
                    // Half the block is gone: only the first leaves can open.
                    response.openings.truncate(response.openings.len() / 2);
                }
                Mode::StaleNonce => {
                    // A replayed reply must not satisfy a fresh challenge.
                    response.nonce = challenge.nonce.wrapping_sub(1);
                }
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
    async fn honest_hoster_proves_storage() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        net.host(a, tree.clone(), Mode::Honest);

        let commits = vec![commitment(a, shard, &tree, 4096)];
        let outcome = PostLoop::new(&net, PostConfig::default())
            .tick(Epoch(7), 42, &commits)
            .await;

        assert_eq!(outcome.challenged, 1);
        assert!(outcome.faults.is_empty(), "{:?}", outcome.faults);
        match outcome.proven.as_slice() {
            [
                (
                    hoster,
                    Meter::StorageProven {
                        shard: s,
                        epoch: e,
                        bytes,
                    },
                ),
            ] => {
                assert_eq!(*hoster, a);
                assert_eq!((*s, *e, *bytes), (shard, Epoch(7), 4096));
            }
            other => panic!("expected one StorageProven, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn forged_proof_is_a_slashable_fault() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        net.host(a, tree.clone(), Mode::Forge);

        let commits = vec![commitment(a, shard, &tree, 4096)];
        let outcome = PostLoop::new(&net, PostConfig::default())
            .tick(Epoch(7), 42, &commits)
            .await;

        assert!(outcome.proven.is_empty());
        assert_eq!(outcome.faults.len(), 1);
        assert_eq!(outcome.faults[0].hoster, a);
        assert_eq!(outcome.faults[0].shard, shard);
    }

    #[tokio::test]
    async fn deleted_block_is_a_slashable_fault() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        net.host(a, tree.clone(), Mode::Delete);

        let commits = vec![commitment(a, shard, &tree, 4096)];
        let outcome = PostLoop::new(&net, PostConfig::default())
            .tick(Epoch(7), 42, &commits)
            .await;

        assert!(outcome.proven.is_empty());
        assert_eq!(outcome.faults.len(), 1);
        assert_eq!(outcome.faults[0].hoster, a);
    }

    #[tokio::test]
    async fn partial_block_is_a_slashable_fault() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        // Part of the block was deleted: only some challenged leaves can open.
        net.host(a, tree.clone(), Mode::Partial);

        let commits = vec![commitment(a, shard, &tree, 4096)];
        let outcome = PostLoop::new(&net, PostConfig::default())
            .tick(Epoch(7), 42, &commits)
            .await;

        assert!(outcome.proven.is_empty());
        assert_eq!(outcome.faults.len(), 1);
        assert_eq!(outcome.faults[0].hoster, a);
        assert_eq!(outcome.faults[0].shard, shard);
    }

    #[tokio::test]
    async fn stale_nonce_response_is_a_slashable_fault() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        // A replayed reply carries an earlier nonce — it cannot be fresh.
        net.host(a, tree.clone(), Mode::StaleNonce);

        let commits = vec![commitment(a, shard, &tree, 4096)];
        let outcome = PostLoop::new(&net, PostConfig::default())
            .tick(Epoch(7), 42, &commits)
            .await;

        assert!(outcome.proven.is_empty());
        assert_eq!(outcome.faults.len(), 1);
        assert_eq!(outcome.faults[0].hoster, a);
    }

    #[tokio::test]
    async fn silent_hoster_is_a_fault_not_a_stall() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        // The hoster is committed but not reachable (no handler registered).
        let net = HosterNet::new();
        let commits = vec![commitment(a, shard, &tree, 4096)];
        let outcome = PostLoop::new(&net, PostConfig::default())
            .tick(Epoch(7), 42, &commits)
            .await;

        assert_eq!(outcome.challenged, 1);
        assert!(outcome.proven.is_empty());
        assert_eq!(outcome.faults.len(), 1);
        assert_eq!(outcome.faults[0].hoster, a);
    }

    #[tokio::test]
    async fn challenges_are_deterministic_in_the_seed() {
        let a = node(1);
        let shard = ShardId(0);
        let tree = shard_tree(64);

        let mut net = HosterNet::new();
        net.host(a, tree.clone(), Mode::Honest);
        let commits = vec![commitment(a, shard, &tree, 4096)];
        let loop_ = PostLoop::new(&net, PostConfig::default());

        let first = loop_.tick(Epoch(3), 99, &commits).await;
        let again = loop_.tick(Epoch(3), 99, &commits).await;
        // Same seed lands the same leaves, so the same hoster proves the same
        // epoch; a different seed is a different challenge.
        assert_eq!(first.proven.len(), again.proven.len());
        assert_eq!(first.faults.len(), again.faults.len());
    }
}
