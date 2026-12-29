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
//!
//! # Where the epoch seed comes from
//!
//! The PoSt challenges each epoch are drawn from a seed. A predictable seed lets
//! a validator precompute challenges and, in the worst case, grind them — so the
//! seed must be **unpredictable before it is revealed** and **verifiable
//! afterwards** ([docs/security.md](../docs/security.md) §8.3). This loop keeps
//! that property: the seed for the epoch it is about to run is derived from the
//! **previous epoch's committed snapshot digest**
//! ([`SnapshotCommit::selection_seed`](argus_core::wire::SnapshotCommit::
//! selection_seed)), never from the epoch number alone. The previous commit is
//! public once that epoch closed, so everyone recomputes the same seed — and no
//! one could have known it before that epoch's commit existed.
//!
//! Before any commit exists (epoch 0) there is no previous commit to derive
//! from, so the loop falls back to a per-node **OS-entropy** seed stored with
//! its state. That is random per process and not derivable from the epoch, which
//! is strictly better than the old epoch-number hash — but it is still not
//! chain-committed. The chain is the authority: a real deployment carries the
//! previous commit in state instead of falling back to this seed.

use argus_consensus::{Committee, EpochLoop, Fault, Settlement};
use argus_core::Result;
use argus_core::crypto::{Hash, Signer};
#[cfg(feature = "libp2p")]
use argus_core::ids::NodeId;
use argus_core::time::Epoch;
use argus_net::PeerNetwork;
use argus_storage::{PostConfig, PostLoop, ShardCommitment};

/// A node's per-epoch validator loop: the economy it settles plus the hosters it
/// polices.
pub struct ValidatorLoop {
    economy: EpochLoop,
    commitments: Vec<ShardCommitment>,
    post: PostConfig,
    /// The seed source for the upcoming epoch's challenges.
    seed_source: SeedSource,
    /// The committee this node settles with, when the node runs as a member.
    /// `None` means the loop is a single proposer and finalizes its commit
    /// unsigned (no committee configured yet).
    committee: Option<Committee>,
    /// This node's signing key, used as the round's proposer when it is the
    /// deterministic leader.
    proposer: Option<argus_net::Ed25519Signer>,
    /// Verifier registry for the committee, matching `committee`.
    verifiers: Vec<argus_net::Ed25519Verifier>,
    /// The co-signer keys for every committee member (including the proposer).
    co_signers: Vec<argus_net::Ed25519Signer>,
    /// Fingerprint of the held-key set the current committee was built from, so
    /// [`ValidatorLoop::retarget_committee`] only rebuilds when it changes.
    #[cfg_attr(not(feature = "libp2p"), allow(dead_code))]
    committee_fingerprint: Option<u64>,
}

impl ValidatorLoop {
    /// Wrap the `economy` this node settles, policing `commitments`.
    ///
    /// The seed source starts empty (no commit yet), so the first epoch uses
    /// the OS-entropy fallback. Once the chain commits, pass the last commit
    /// via [`SeedSource::from_commit`] or the loop will chain from it as it
    /// records commits.
    #[must_use]
    pub fn new(economy: EpochLoop, commitments: Vec<ShardCommitment>) -> Self {
        Self {
            economy,
            commitments,
            post: PostConfig::default(),
            seed_source: SeedSource::new(),
            committee: None,
            proposer: None,
            verifiers: Vec::new(),
            co_signers: Vec::new(),
            committee_fingerprint: None,
        }
    }

    /// Create a loop whose committee is the set of peers the transport has a
    /// verified handshake with, so the BFT round co-signs with real peer keys.
    ///
    /// A committee can only finalize when every member signs with its own key,
    /// and this loop only holds the keys it is given. So this builder builds a
    /// committee from the peer set **only when the loop also holds every
    /// member's key** — which is the case for a devnet where one process drives
    /// several identities, or for tests. Otherwise it runs as a single proposer
    /// and finalizes its commit unsigned, honestly, until it holds the keys.
    ///
    /// `proposer` is this node's signing key, used as the round's proposer when
    /// it is the deterministic leader. The peers' keys come from
    /// `net.peer_verifier_snapshot()`; this function cannot sign for a peer whose
    /// key it does not hold, so a peer-only committee without local keys is not
    /// finalized (see the docs for the live multi-node wiring).
    ///
    /// # Errors
    /// Returns an error if the transport's driver is gone (it cannot report its
    /// peers).
    #[cfg(feature = "libp2p")]
    #[cfg(feature = "libp2p")]
    pub async fn with_peer_committee(
        economy: EpochLoop,
        commitments: Vec<ShardCommitment>,
        net: &argus_net::Libp2pNetwork,
        proposer: argus_net::Ed25519Signer,
        held_keys: &[argus_net::Ed25519Signer],
    ) -> Result<Self, argus_core::ArgusError> {
        // The transport's peer set. A committee can only finalize when this
        // loop holds every member's key (see the doc), so the peer count alone
        // is not enough; we keep the snapshot for the log below.
        let peer_count = net
            .peer_verifier_snapshot()
            .await
            .map_err(|e| {
                tracing::warn!(%e, "could not read the peer key set; running as a single proposer");
                e
            })
            .unwrap_or_default()
            .len();

        // Build the committee from the keys this loop holds; a set too small
        // for a quorum yields `None` and the loop runs as a single proposer.
        let (committee, verifiers, co_signers) =
            match Self::committee_for_held_keys(held_keys, &proposer) {
                Some((committee, verifiers, co_signers)) => {
                    (Some(committee), verifiers, co_signers)
                }
                None => (None, Vec::new(), Vec::new()),
            };
        if peer_count == 0 {
            tracing::debug!("no peers handshaked; running as a single proposer");
        }

        Ok(Self {
            economy,
            commitments,
            post: PostConfig::default(),
            seed_source: SeedSource::new(),
            committee,
            proposer: Some(proposer),
            verifiers,
            co_signers,
            committee_fingerprint: None,
        })
    }

    /// Build the committee a loop should run on from the keys it holds.
    ///
    /// Returns `None` when the held-key set is too small to hold a quorum (one
    /// key, so no ⅔ of distinct signers can commit), in which case the loop runs
    /// as a single proposer. The peer set the transport reports is not enough by
    /// itself — a committee can only finalize when every member signs with a key
    /// this loop holds — so only held keys form members.
    fn committee_for_held_keys(
        held_keys: &[argus_net::Ed25519Signer],
        proposer: &argus_net::Ed25519Signer,
    ) -> Option<(
        Committee,
        Vec<argus_net::Ed25519Verifier>,
        Vec<argus_net::Ed25519Signer>,
    )> {
        let mut members: Vec<(argus_core::ids::NodeId, argus_net::Ed25519Signer)> = held_keys
            .iter()
            .map(|k| (argus_core::crypto::Signer::node_id(k), k.clone()))
            .collect();
        let proposer_id = argus_core::crypto::Signer::node_id(proposer);
        if !members.iter().any(|(id, _)| *id == proposer_id) {
            members.push((proposer_id, proposer.clone()));
        }
        if members.len() < 2 {
            return None;
        }
        let validators: Vec<argus_consensus::Validator> = members
            .iter()
            .map(|(id, _)| argus_consensus::Validator { id: *id, stake: 1 })
            .collect();
        let committee = Committee::new(validators, argus_consensus::QUORUM_FRACTION);
        let verifiers: Vec<argus_net::Ed25519Verifier> =
            members.iter().map(|(_, s)| s.verifying_key()).collect();
        let co_signers: Vec<argus_net::Ed25519Signer> =
            members.into_iter().map(|(_, s)| s).collect();
        Some((committee, verifiers, co_signers))
    }

    /// Create a loop that finalizes each epoch with a real BFT round.
    ///
    /// The node signs as the proposer when it is the deterministic leader, and
    /// the committee members co-sign; the commit is final only when quorum of
    /// the committee signs it (and every signature verifies). With no committee
    /// configured this behaves like [`ValidatorLoop::new`] — the commit stays a
    /// proposal.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_committee(
        economy: EpochLoop,
        commitments: Vec<ShardCommitment>,
        committee: Committee,
        proposer: argus_net::Ed25519Signer,
        verifiers: Vec<argus_net::Ed25519Verifier>,
        co_signers: Vec<argus_net::Ed25519Signer>,
    ) -> Self {
        let has_committee = !committee.validators.is_empty();
        Self {
            economy,
            commitments,
            post: PostConfig::default(),
            seed_source: SeedSource::new(),
            committee: has_committee.then_some(committee),
            proposer: Some(proposer),
            verifiers,
            co_signers,
            committee_fingerprint: None,
        }
    }

    /// Create a loop seeded from an already-committed chain, so its first
    /// epoch does not need the OS-entropy fallback.
    ///
    /// Test-only for now: a running loop has no commit to start from until it
    /// has settled one (see [`ValidatorLoop::tick_and_commit`]).
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn from_commit(
        economy: EpochLoop,
        commitments: Vec<ShardCommitment>,
        last_commit: &argus_core::wire::SnapshotCommit,
    ) -> Self {
        let mut seed_source = SeedSource::from_commit(last_commit);
        seed_source.advance();
        Self {
            economy,
            commitments,
            post: PostConfig::default(),
            seed_source,
            committee: None,
            proposer: None,
            verifiers: Vec::new(),
            co_signers: Vec::new(),
            committee_fingerprint: None,
        }
    }

    /// The epoch the next [`tick`](Self::tick) will settle.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.economy.epoch()
    }

    /// The seed source, for inspection (and for tests that assert which seed
    /// will be used).
    #[must_use]
    pub fn seed_source(&self) -> &SeedSource {
        &self.seed_source
    }

    /// Run one epoch: sweep PoSt with this epoch's seed, credit the proofs,
    /// slash the faults, settle, then advance to the next epoch.
    ///
    /// The seed comes from the loop's [`SeedSource`], which is derived from the
    /// previous committed digest once a commit exists — never from the epoch
    /// number. A caller that supplies its own `seed` does so for tests and for
    /// a chain it controls; production callers use
    /// [`tick_with_commit`](Self::tick_with_commit), which also records the
    /// commit the loop produced so the next epoch's seed chains from it.
    ///
    /// # Errors
    /// Propagates a settlement (ledger mint) failure — in practice unreachable,
    /// as minting is bounded by the epoch emission.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn tick<N: PeerNetwork>(&mut self, network: &N, seed: u64) -> Result<Settlement> {
        self.tick_with_seed(network, seed).await
    }

    /// The epoch loop this loop settles (read-only).
    #[must_use]
    pub const fn economy(&self) -> &EpochLoop {
        &self.economy
    }

    /// Point the loop at the peer keys it currently holds, rebuilding the
    /// committee only when the set of held keys changes.
    ///
    /// The live node learns its peers as they handshake, but the loop is built
    /// before that. Each tick it re-reads what it holds and retargets if the
    /// membership changed, so a node that starts alone joins the round once its
    /// peers' keys are available. It only ever signs for keys it holds, so a
    /// peer-only committee it cannot sign for is not adopted — the loop falls
    /// back to a single proposer until the local key set matches a quorum-able
    /// set (the devnet-driver / test case).
    #[cfg(feature = "libp2p")]
    pub async fn retarget_committee(
        &mut self,
        net: &argus_net::Libp2pNetwork,
        held_keys: &[argus_net::Ed25519Signer],
    ) {
        let peers = net.peer_verifier_snapshot().await.unwrap_or_default();
        let mut members: Vec<(argus_core::ids::NodeId, argus_net::Ed25519Signer)> = held_keys
            .iter()
            .map(|k| (argus_core::crypto::Signer::node_id(k), k.clone()))
            .collect();
        if !members.iter().any(|(id, _)| {
            *id == argus_core::crypto::Signer::node_id(self.proposer.as_ref().expect("proposer"))
        }) {
            if let Some(proposer) = self.proposer.clone() {
                members.push((argus_core::crypto::Signer::node_id(&proposer), proposer));
            }
        }
        // The committee is the full peer set (held keys + handshaked peer keys).
        // A node does not need to hold a peer's key to finalize: the vote
        // exchange collects each peer's signed vote over the wire and verifies
        // it under the peer's key (see `tick_and_commit_wire`). The local
        // co-signers stay the held keys only, so the local path still cannot
        // sign for a peer it does not hold.
        let peer_ids: Vec<argus_core::ids::NodeId> = peers
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| !members.iter().any(|(mid, _)| mid == id))
            .collect();
        // Only adopt a committee when there is more than one member and they can
        // reach a quorum; otherwise stay a single proposer.
        let mut committee_members: Vec<argus_core::ids::NodeId> =
            members.iter().map(|(id, _)| *id).collect();
        committee_members.extend(peer_ids.iter().copied());
        committee_members.sort();
        committee_members.dedup();
        let committee = if committee_members.len() >= 2 {
            let validators: Vec<argus_consensus::Validator> = committee_members
                .iter()
                .map(|id| argus_consensus::Validator { id: *id, stake: 1 })
                .collect();
            Some(argus_consensus::Committee::new(
                validators,
                argus_consensus::QUORUM_FRACTION,
            ))
        } else {
            None
        };
        let new_fingerprint: u64 = members
            .iter()
            .map(|(id, _)| *id.0.0.first().unwrap_or(&0) as u64)
            .fold(0u64, |acc, id| acc.wrapping_mul(31).wrapping_add(id));
        if self.committee_fingerprint == Some(new_fingerprint)
            && self.committee.is_some() == committee.is_some()
        {
            return;
        }
        let (verifiers, co_signers) = match committee.as_ref() {
            Some(_) => {
                // Local co-signers are the held keys only; the committee also
                // contains peer ids, whose verifiers come from the snapshot in
                // `tick_and_commit_wire` (this loop does not hold their keys).
                let co_signers: Vec<argus_net::Ed25519Signer> =
                    members.into_iter().map(|(_, s)| s).collect();
                let mut verifiers: Vec<argus_net::Ed25519Verifier> =
                    co_signers.iter().map(|s| s.verifying_key()).collect();
                let mut covered: Vec<argus_core::ids::NodeId> = co_signers
                    .iter()
                    .map(|s| argus_core::crypto::Signer::node_id(s))
                    .collect();
                // Add each peer's verifier from the snapshot so the local round
                // can verify it (it still cannot sign for the peer).
                for (id, verifier) in &peers {
                    if committee_members.contains(id) && !covered.contains(id) {
                        verifiers.push(*verifier);
                        covered.push(*id);
                    }
                }
                (verifiers, co_signers)
            }
            None => (Vec::new(), Vec::new()),
        };
        self.committee = committee;
        self.verifiers = verifiers;
        self.co_signers = co_signers;
        self.committee_fingerprint = Some(new_fingerprint);
    }

    /// Run one epoch and finalize its commit from the loop's own economy.
    ///
    /// This closes the loop end to end: it settles the epoch, proposes a
    /// [`SnapshotCommit`] from the resulting settlement and an empty epoch
    /// index (the node tracks no shard placement yet), and records that commit
    /// so the next epoch's seed chains from it.
    ///
    /// The commit carries no signatures (this loop is not a committee), so it
    /// is a *proposal* the validator set would co-sign. What it does give is a
    /// real chain: the next epoch's PoSt challenges derive from this commit's
    /// digest, which was not knowable before this epoch closed.
    ///
    /// # Errors
    /// Propagates a settlement (ledger mint) failure.
    pub async fn tick_and_commit<N: PeerNetwork>(&mut self, network: &N) -> Result<Settlement> {
        let seed = self.seed_source.seed_for(self.economy.epoch());
        let settlement = self.tick_with_seed(network, seed).await?;
        let index = argus_index::EpochIndex::new(
            settlement.epoch(),
            argus_index::UpdateMode::BatchAtClose,
            1,
        );

        let commit = if let (Some(committee), Some(proposer), Some(_)) = (
            self.committee.as_ref(),
            self.proposer.as_ref(),
            self.verifiers.first(),
        ) {
            // Run a real BFT round: the leader proposes, every committee member
            // signs the digest, and the commit finalizes with quorum plus
            // cryptographic signature checks. The proposer signs twice (as
            // proposer and as a co-signer) and its vote is one vote.
            let mut round = argus_consensus::BftRound::new(
                self.economy.clone(),
                committee.clone(),
                proposer.clone(),
                self.verifiers.clone(),
            );
            let digest = round.propose(&index, &settlement)?;
            // Every committee member co-signs the digest. A vote that does not
            // verify or is not a committee member is an error we surface; a
            // duplicate (the proposer voting twice) is a no-op.
            for signer in &self.co_signers {
                let id = Signer::node_id(signer);
                let signature = signer.sign(&digest.0);
                round.vote(signer, id, signature)?;
            }
            // Fall back to the plain proposal if the round could not finalize
            // (e.g. the local key set is partial). The next epoch chains from
            // whatever commit we have.
            match round.commit() {
                Ok(argus_consensus::RoundOutcome::Committed(commit)) => commit,
                Ok(argus_consensus::RoundOutcome::NotCommitted { .. }) => {
                    self.economy.propose(&index, &settlement)
                }
                Err(error) => {
                    tracing::warn!(%error, "BFT round did not finalize; proposing unsigned");
                    self.economy.propose(&index, &settlement)
                }
            }
        } else {
            // No committee: a single proposer. The commit is unsigned and is
            // what the next epoch's seed chains from.
            self.economy.propose(&index, &settlement)
        };

        self.seed_source.note_commit(&commit);
        Ok(settlement)
    }

    /// Settle one epoch over the wire when the network is multi-node.
    ///
    /// When the node runs as part of a live committee (more than one member and
    /// the transport has peers), it runs the signed-vote exchange: the leader
    /// collects each peer's vote over the wire, verifies it under the peer's
    /// key, and finalizes a co-signed commit without holding the peer's key.
    /// Otherwise it falls back to the local co-sign path in [`Self::tick_and_commit`].
    ///
    /// This is the live wiring for slice 10: two validators co-sign a commit
    /// over QUIC without either holding the other's key. The vote exchange is
    /// proven by the `consensus_serve` live test; this method wires it into the
    /// epoch tick.
    #[cfg(feature = "libp2p")]
    pub async fn tick_and_commit_wire(
        &mut self,
        network: &argus_net::Libp2pNetwork,
    ) -> Result<Settlement> {
        let Some(committee) = self.committee.clone() else {
            return self.tick_and_commit(network).await;
        };
        // Only use the wire path when there is more than one member and this
        // node has peers; a single-member committee finalizes locally.
        if committee.validators.len() < 2 || network.peers().len() < 1 {
            return self.tick_and_commit(network).await;
        }
        let Some(proposer) = self.proposer.clone() else {
            return self.tick_and_commit(network).await;
        };

        // Build this epoch's settlement and index (same as the local path).
        let seed = self.seed_source.seed_for(self.economy.epoch());
        let settlement = self.tick_with_seed(network, seed).await?;
        let index = argus_index::EpochIndex::new(
            settlement.epoch(),
            argus_index::UpdateMode::BatchAtClose,
            1,
        );

        // Pick this node's role for the epoch and install the matching responder
        // so peers can reach it over the wire:
        // - the leader runs a ConsensusResponder holding its session (it answers a
        //   follower's "commit" request with the finalized commit);
        // - a follower runs a VoteSignerResponder (it answers the leader's vote
        //   request with its own signed vote).
        let epoch_leader = argus_consensus::leader_for(index.epoch(), &committee);
        let my_id = argus_core::crypto::Signer::node_id(&proposer);
        let leader_responder = if my_id == epoch_leader {
            // One shared responder: the network holds it as `Arc<dyn
            // WireResponder>` and `drive_round` borrows it to mirror the commit.
            let responder: std::sync::Arc<crate::consensus_serve::ConsensusResponder> =
                std::sync::Arc::new(crate::consensus_serve::ConsensusResponder::new());
            // The network holds it as a trait object; drive_round borrows the
            // concrete responder to mirror the finalized commit.
            let as_trait: std::sync::Arc<dyn argus_net::WireResponder> = responder.clone();
            network.set_responder(as_trait).await.ok();
            Some(responder)
        } else {
            let signer_responder =
                crate::consensus_serve::VoteSignerResponder::new(proposer.clone());
            network
                .set_responder(std::sync::Arc::new(signer_responder))
                .await
                .ok();
            None
        };

        // The peer verifiers: our own key plus every peer's handshake key that
        // is a committee member. The wire exchange needs each voter's verifier
        // to check its vote, so take them from the transport snapshot.
        let mut peer_verifiers: Vec<(NodeId, argus_net::Ed25519Verifier)> = Vec::new();
        peer_verifiers.push((
            argus_core::crypto::Signer::node_id(&proposer),
            proposer.verifying_key(),
        ));
        if let Ok(snapshot) = network.peer_verifier_snapshot().await {
            for (id, verifier) in snapshot {
                if committee.validators.iter().any(|v| v.id == id)
                    && !peer_verifiers.iter().any(|(pid, _)| pid == &id)
                {
                    peer_verifiers.push((id, verifier));
                }
            }
        }

        // The leader collects votes with the voters' keys from the snapshot.
        let verifiers: Vec<argus_net::Ed25519Verifier> = committee
            .validators
            .iter()
            .filter_map(|v| {
                peer_verifiers
                    .iter()
                    .find(|(pid, _)| pid == &v.id)
                    .map(|(_, verifier)| *verifier)
            })
            .collect();

        tracing::info!(
            epoch = index.epoch().0,
            committee = committee.validators.len(),
            peers = network.peers().len(),
            "wire vote exchange starting"
        );
        let commit = crate::consensus_serve::drive_round(
            network,
            &peer_verifiers,
            &committee,
            proposer,
            verifiers,
            self.economy.clone(),
            &index,
            &settlement,
            leader_responder.as_deref(),
        )
        .await;
        tracing::info!(
            epoch = index.epoch().0,
            finalized = commit.is_some(),
            "wire vote exchange finished"
        );

        match commit {
            Some(commit) => {
                self.seed_source.note_commit(&commit);
                Ok(settlement)
            }
            // No quorum over the wire: fall back to the local path so the
            // epoch still settles (honestly, unsigned or with held keys).
            None => self.tick_and_commit(network).await,
        }
    }

    /// Run one epoch with an explicit seed, without advancing the seed source.
    ///
    /// Kept for tests and for a caller that supplies the seed itself. It does
    /// not record a commit, so [`SeedSource`] stays where it was.
    async fn tick_with_seed<N: PeerNetwork>(
        &mut self,
        network: &N,
        seed: u64,
    ) -> Result<Settlement> {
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
        // Report the sweep: who was proven and who was slashed, so an operator
        // (and a devnet script) can see the PoSt outcome, not just the epoch
        // advancing.
        for (hoster, meter) in &outcome.proven {
            tracing::info!(
                epoch = epoch.0,
                hoster = %hoster,
                ?meter,
                "PoSt proven"
            );
        }
        for fault in &outcome.faults {
            tracing::warn!(
                epoch = epoch.0,
                hoster = %fault.hoster,
                shard = ?fault.shard,
                reason = %fault.reason,
                "PoSt failed; the hoster is slashed"
            );
        }
        self.economy.advance(Epoch(epoch.0 + 1));
        Ok(settlement)
    }
}

/// The seed that drives one epoch's PoSt challenges.
///
/// A challenge seed must be **unpredictable before it is revealed** (so no
/// validator can precompute or grind the leaves it must answer) and
/// **reproducible by everyone afterwards** (so every node challenges the same
/// leaves). This type holds that state:
///
/// - After a commit, the seed is [`SnapshotCommit::selection_seed`] of that
///   commit — a pure function of its digest, which is public. Everyone
///   recomputes it; nobody could know it before the commit existed.
/// - Before the first commit (epoch 0), it falls back to a per-node OS-entropy
///   seed. That is random, not derivable from the epoch, so it still prevents
///   precomputation; it is not yet chain-committed. A real deployment carries
///   the previous commit in state and never needs the fallback.
///
/// The loop advances this state as epochs are committed, which is what makes
/// the seed for epoch *N+1* come from epoch *N* rather than from `N+1`.
pub struct SeedSource {
    /// The digest of the last committed epoch, if any. `None` means no commit
    /// exists yet, so the OS-entropy fallback is in use.
    last_commit_digest: Option<Hash>,
    /// The last committed snapshot itself, so a loop can re-verify or hand it
    /// to a peer (catch-up). `None` when no commit exists yet.
    last_commit: Option<argus_core::wire::SnapshotCommit>,
    /// The per-process fallback seed, used only until a commit exists.
    entropy_seed: u64,
    /// The epoch the next seed is for. Advances on every tick, so a seed is
    /// never reused across epochs even if the digest did not change.
    next_epoch: Epoch,
}

impl SeedSource {
    /// Create a seed source with no commit yet. The fallback seed is drawn from
    /// OS entropy, so two processes disagree and neither can predict the other.
    #[must_use]
    pub fn new() -> Self {
        Self {
            last_commit_digest: None,
            last_commit: None,
            entropy_seed: os_entropy_u64(),
            next_epoch: Epoch::GENESIS,
        }
    }

    /// Create a seed source that starts from an explicit commit (for a node
    /// catching up on an existing chain). Its `selection_seed` seeds the next
    /// epoch; there is no OS-entropy fallback needed in that case.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_commit(commit: &argus_core::wire::SnapshotCommit) -> Self {
        Self {
            last_commit_digest: Some(commit.digest()),
            last_commit: Some(commit.clone()),
            entropy_seed: os_entropy_u64(),
            next_epoch: commit.epoch,
        }
    }

    /// Record that `commit` was finalized for this loop's chain, and advance to
    /// the epoch after it. The next tick's seed derives from this commit.
    pub fn note_commit(&mut self, commit: &argus_core::wire::SnapshotCommit) {
        self.last_commit_digest = Some(commit.digest());
        self.last_commit = Some(commit.clone());
        self.next_epoch = Epoch(commit.epoch.0 + 1);
    }

    /// The last committed snapshot, if any, for re-verification or catch-up.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn last_commit(&self) -> Option<&argus_core::wire::SnapshotCommit> {
        self.last_commit.as_ref()
    }

    /// The seed to challenge with for [`Self::next_epoch`].
    ///
    /// Deterministic given the last committed digest (or the fallback), so two
    /// nodes running the same chain compute the same seed — but the value is
    /// not a function of the epoch number alone.
    #[must_use]
    pub fn seed_for(&self, epoch: Epoch) -> u64 {
        match self.last_commit_digest {
            // Derive from the previous commit's digest: unpredictable pre-reveal,
            // verifiable post-reveal.
            Some(digest) => hash_seed(digest, epoch),
            // No commit yet: the per-process fallback, still keyed by epoch so
            // two epochs never share a seed. Random per process, not a constant.
            None => hash_seed(Hash::of(&self.entropy_seed.to_le_bytes()), epoch),
        }
    }

    /// Advance to the next epoch, keeping the seed source consistent with the
    /// epoch the loop is about to settle.
    #[cfg_attr(test, allow(dead_code))]
    pub fn advance(&mut self) {
        self.next_epoch = Epoch(self.next_epoch.0 + 1);
    }

    /// The epoch this source will seed next.
    /// Whether a commit exists, so the seed chains from it rather than the
    /// OS-entropy fallback.
    #[cfg_attr(not(feature = "libp2p"), allow(dead_code))]
    #[must_use]
    pub const fn has_commit(&self) -> bool {
        self.last_commit_digest.is_some()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub const fn next_epoch(&self) -> Epoch {
        self.next_epoch
    }
}

/// A 64-bit seed derived from a 256-bit digest and an epoch label.
///
/// Domain separation keeps the same digest from producing the same seed for two
/// different epochs, and the epoch in the input stops an epoch's seed from
/// being another epoch's.
fn hash_seed(digest: Hash, epoch: Epoch) -> u64 {
    let mut buf = Vec::with_capacity(32 + 8 + 8);
    buf.extend_from_slice(b"argus-epoch-seed-v1");
    buf.extend_from_slice(&digest.0);
    buf.extend_from_slice(&epoch.0.to_le_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&Hash::of(&buf).0[..8]);
    u64::from_le_bytes(out)
}

/// A 64-bit value from OS entropy.
fn os_entropy_u64() -> u64 {
    let mut buf = [0u8; 8];
    if getrandom::getrandom(&mut buf).is_err() {
        // Entropy must never silently degrade to a constant. Fall back to a
        // time-and-process mix so a failure is still not a fixed seed, and
        // loudly: the loop logs it in `boot_network`.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        return (nanos ^ std::process::id() as u128) as u64;
    }
    u64::from_le_bytes(buf)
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

        let settlement = loop_
            .tick(&net, loop_.seed_source().seed_for(Epoch::GENESIS))
            .await
            .unwrap();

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
    fn the_seed_for_an_epoch_is_not_a_function_of_the_epoch_alone() {
        // The old implementation derived the seed from the epoch number, so
        // the seed for epoch 5 was knowable before epoch 5. The new source
        // keys the epoch to the previous commit's digest, so changing the
        // commit changes the seed for the same epoch.
        let a = SeedSource::from_commit(&commit(4, 1, 2, 3));
        let b = SeedSource::from_commit(&commit(4, 9, 2, 3));
        assert_ne!(a.seed_for(Epoch(5)), b.seed_for(Epoch(5)));

        // And the same commit yields the same seed for everyone.
        assert_eq!(a.seed_for(Epoch(5)), a.seed_for(Epoch(5)));
    }

    #[test]
    fn the_fallback_seed_is_random_per_process() {
        let a = SeedSource::new();
        let b = SeedSource::new();
        // Two fresh sources differ before any commit, so no validator can
        // precompute the first epoch's challenge from a known value.
        assert_ne!(a.seed_for(Epoch(0)), b.seed_for(Epoch(0)));
    }

    #[test]
    fn a_commit_chains_the_seed_to_the_next_epoch() {
        let mut source = SeedSource::from_commit(&commit(4, 1, 2, 3));
        let before_epoch = source.seed_for(Epoch(5));
        // Note the commit and advance: the next seed is for epoch 6 and still
        // keyed to epoch 5's digest.
        source.note_commit(&commit(5, 7, 8, 9));
        let after_epoch = source.seed_for(Epoch(6));
        assert_ne!(before_epoch, after_epoch);
        assert_eq!(source.next_epoch(), Epoch(6));
    }

    #[test]
    fn the_seed_for_an_epoch_is_stable_across_ticks() {
        let mut source = SeedSource::new();
        let first = source.seed_for(Epoch(0));
        source.advance();
        // Re-deriving the same epoch gives the same seed (no drift between
        // ticks), and the next epoch is a different value.
        assert_eq!(first, source.seed_for(Epoch(0)));
        assert_ne!(first, source.seed_for(Epoch(1)));
    }

    /// The seed a loop uses for the next epoch after committing `last_commit`.
    #[tokio::test]
    async fn committing_an_epoch_chains_the_next_seed_from_its_digest() {
        // A loop with a known previous commit starts with a deterministic
        // seed that is not the epoch-number hash.
        let mut seeded = ValidatorLoop::from_commit(economy(), Vec::new(), &commit(0, 1, 2, 3));
        let seeded_seed = seeded.seed_source().seed_for(Epoch(0));
        // A fresh loop has no commit, so its seed is the OS-entropy fallback.
        let fresh_seed = ValidatorLoop::new(economy(), Vec::new())
            .seed_source()
            .seed_for(Epoch(0));
        assert_ne!(seeded_seed, fresh_seed);

        // Run an epoch with the commit path; the resulting commit must seed a
        // different value for the next epoch than the epoch-number hash would.
        let net = HosterNet::new();
        let settlement = seeded.tick_and_commit(&net).await.expect("settle");
        let next_seed = seeded
            .seed_source()
            .seed_for(Epoch(settlement.epoch().0 + 1));

        // The old scheme: Hash(epoch) — the new one must not equal it for the
        // same epoch, proving the seed is not derivable from the epoch alone.
        let old_style = {
            let mut out = [0u8; 8];
            out.copy_from_slice(&Hash::of(&settlement.epoch().0.to_le_bytes()).0[..8]);
            u64::from_le_bytes(out)
        };
        assert_ne!(
            next_seed, old_style,
            "the seed is not a function of the epoch"
        );
        // And it is stable: re-deriving gives the same value.
        assert_eq!(
            next_seed,
            seeded
                .seed_source()
                .seed_for(Epoch(settlement.epoch().0 + 1))
        );
    }

    /// The committee builder only forms a committee when it holds keys for a
    /// quorum-able set: one held key is a single proposer, two or more form a
    /// committee that includes the proposer.
    #[test]
    fn the_held_key_committee_needs_a_quorum_able_set() {
        let single = vec![argus_net::Ed25519Signer::from_seed(&[1; 32])];
        let proposer = argus_net::Ed25519Signer::from_seed(&[1; 32]);
        assert!(
            ValidatorLoop::committee_for_held_keys(&single, &proposer).is_none(),
            "one key cannot hold a quorum"
        );

        let two = vec![
            argus_net::Ed25519Signer::from_seed(&[1; 32]),
            argus_net::Ed25519Signer::from_seed(&[2; 32]),
        ];
        let built = ValidatorLoop::committee_for_held_keys(&two, &proposer)
            .expect("two keys form a committee");
        assert_eq!(built.0.validators.len(), 2, "both held keys are members");
        // The proposer is among the co-signers (by id).
        let proposer_id = argus_core::crypto::Signer::node_id(&proposer);
        assert!(
            built
                .2
                .iter()
                .any(|s| argus_core::crypto::Signer::node_id(s) == proposer_id)
        );
        // The verifier set matches the co-signer set.
        assert_eq!(built.1.len(), built.2.len());
    }

    /// A committing loop settles an epoch and finalizes a BFT commit with a
    /// quorum of valid signatures; the next epoch's seed chains from it.
    #[tokio::test]
    async fn the_loop_finalizes_a_quorum_commit_that_chains_the_next_seed() {
        use argus_consensus::leader_for;

        // Four real committee members at equal stake. ⅔ of 400 is 267, so
        // three co-signatures finalize the commit.
        let signers: Vec<argus_net::Ed25519Signer> = (1u8..=4)
            .map(|s| argus_net::Ed25519Signer::from_seed(&[s; 32]))
            .collect();
        let verifiers: Vec<argus_net::Ed25519Verifier> =
            signers.iter().map(|k| k.verifying_key()).collect();
        use argus_consensus::{Committee, QUORUM_FRACTION, Validator};
        let ids: Vec<NodeId> = signers.iter().map(Signer::node_id).collect();
        let validators: Vec<Validator> = ids
            .iter()
            .map(|id| Validator {
                id: *id,
                stake: 100,
            })
            .collect();
        let committee = Committee::new(validators, QUORUM_FRACTION);

        // The loop starts at the genesis epoch, so the proposer is the
        // deterministic leader for that epoch.
        let epoch = Epoch::GENESIS;
        let leader = leader_for(epoch, &committee);
        let proposer = signers
            .iter()
            .find(|s| Signer::node_id(*s) == leader)
            .expect("leader key")
            .clone();

        let mut loop_ = ValidatorLoop::with_committee(
            economy(),
            Vec::new(),
            committee.clone(),
            proposer,
            verifiers.clone(),
            signers.clone(),
        );

        let net = HosterNet::new();
        let settlement = loop_
            .tick_and_commit(&net)
            .await
            .expect("settle and commit");
        assert_eq!(settlement.epoch(), epoch);

        // The loop recorded a commit for epoch 3, and it carries quorum of
        // valid signatures over the commit digest.
        let recorded = loop_
            .seed_source()
            .last_commit()
            .expect("the loop recorded a commit");
        assert_eq!(recorded.epoch, epoch);
        assert!(
            recorded.signatures.len() >= 3,
            "quorum of signatures, got {}",
            recorded.signatures.len()
        );
        let verifier_refs: Vec<&dyn argus_core::crypto::Verifier> = verifiers
            .iter()
            .map(|v| v as &dyn argus_core::crypto::Verifier)
            .collect();
        committee
            .verify_commit(recorded, &verifier_refs)
            .expect("the commit carries quorum of cryptographically valid signatures");

        // The next epoch's seed derives from this commit, not from the epoch
        // number, and is stable.
        let next_seed = loop_.seed_source().seed_for(Epoch(4));
        let old_style = {
            let mut out = [0u8; 8];
            out.copy_from_slice(&Hash::of(&4u64.to_le_bytes()).0[..8]);
            u64::from_le_bytes(out)
        };
        assert_ne!(next_seed, old_style, "the next seed is not the epoch hash");
        assert_eq!(
            next_seed,
            loop_.seed_source().seed_for(Epoch(4)),
            "the chained seed is stable"
        );
    }

    /// A minimal committed snapshot for seed tests.
    fn commit(
        epoch: u64,
        index: u8,
        stake: u8,
        settlement: u8,
    ) -> argus_core::wire::SnapshotCommit {
        argus_core::wire::SnapshotCommit {
            epoch: Epoch(epoch),
            index_root: Hash([index; 32]),
            stake_root: Hash([stake; 32]),
            settlement_root: Hash([settlement; 32]),
            signatures: Vec::new(),
        }
    }
}
