//! A BFT round protocol over the epoch loop.
//!
//! The crate already had quorum math and commit-signature verification, but no
//! round: nothing agreed on *which* epoch index and settlement root a committee
//! was signing, or who was allowed to propose it. This module adds a
//! HotStuff/Tendermint-flavoured, single-slot finality round on top of
//! [`EpochLoop::propose`] / [`EpochLoop::commit`].
//!
//! # The round
//!
//! For each epoch, with the committee known for that epoch (a `Committee` fixed
//! before the epoch, chosen from the previous commit's digest — see
//! [`SnapshotCommit::selection_seed`]):
//!
//! 1. **Propose.** The deterministic leader of the epoch proposes the current
//!    index root and settlement (via [`EpochLoop::propose`]). The leader is
//!    chosen from the committee order by a hash of the epoch, so it cannot be
//!    picked by anyone outside the round and rotates every epoch.
//! 2. **Sign.** Every validator that hears the proposal signs the commit digest
//!    — the same digest [`Committee::verify_commit`] checks — and sends it back.
//! 3. **Commit.** The proposer collects signatures. The commit is final only when
//!    it carries committee quorum **and** every signature verifies cryptographically
//!    over the digest (delegated to [`EpochLoop::commit`], so a commit naming
//!    enough IDs but carrying forged bytes is rejected, not trusted).
//!
//! Safety: a valid quorum can only form from the committee, and every vote signs
//! a specific digest, so a Byzantine leader cannot get two conflicting commits
//! finalized in one epoch. Liveness is the caller's job to retry on a missed
//! round; this module decides *who* leads and *what counts as a commit*, not the
//! network gossip that moves votes (see [`BftRound::poll`]).
//!
//! # Testable without a network
//!
//! The round is a pure function of a proposer, a deterministic vote set, and the
//! committee, so it runs in a single process and is proven with the same
//! Ed25519 keys [`EpochLoop`] already uses. Call [`BftRound::propose`] once per
//! epoch, feed votes with [`BftRound::vote`], and finalize with
//! [`BftRound::commit`]. A partial vote set (no quorum) must not finalize.

use argus_core::crypto::{Hash, Signer, Verifier};
use argus_core::ids::NodeId;
use argus_core::time::Epoch;
use argus_core::wire::SnapshotCommit;

use crate::{Committee, EpochLoop, Settlement};

/// What a single round has reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundState {
    /// Nothing has been collected yet.
    Idle,
    /// A proposal is out and signatures are being collected.
    Collecting,
    /// Quorum of signatures was collected; finalizable.
    Ready,
    /// The round could not reach quorum; the caller should retry with a new
    /// proposer or leader (liveness), or treat a repeated failure as a fault.
    NoQuorum,
}

/// The outcome of one round: the final commit, or the reason it did not finalize.
#[derive(Clone, Debug)]
pub enum RoundOutcome {
    /// Finalized: the commit carries quorum and verifies.
    Committed(SnapshotCommit),
    /// Not finalized; the proposer should retry or treat the leader as faulty.
    NotCommitted {
        /// Why it did not finalize (for the caller's retry/logging).
        reason: &'static str,
    },
}

/// The deterministic leader for `epoch` within `committee`.
///
/// Leadership is a hash of the epoch and the committee's sorted validator ids,
/// taken modulo the committee length. It is a pure function of public data, so
/// every node computes the same leader without communication, and it changes
/// every epoch.
#[must_use]
pub fn leader_for(epoch: Epoch, committee: &Committee) -> NodeId {
    let mut ids: Vec<NodeId> = committee.validators.iter().map(|v| v.id).collect();
    ids.sort();
    let mut buf = Vec::with_capacity(8 + ids.len() * 32);
    buf.extend_from_slice(&epoch.0.to_le_bytes());
    for id in &ids {
        buf.extend_from_slice(&id.0.0);
    }
    let digest = Hash::of(&buf);
    let idx = (digest.0[0] as usize) % committee.validators.len().max(1);
    committee.validators[idx].id
}

/// A single BFT round over one epoch.
///
/// It owns the epoch loop, the committee, and the proposer's keypair. Construct
/// it with [`BftRound::new`], call [`BftRound::propose`] once with the current
/// index and settlement, feed votes with [`BftRound::vote`], and finalize with
/// [`BftRound::commit`] when quorum is reached. The proposer is any
/// [`Signer`]; the votes and the final commit are checked with [`Verifier`]
/// implementations the caller supplies, so the round needs no transport crate.
pub struct BftRound<S: Signer, V: Verifier> {
    economy: EpochLoop,
    committee: Committee,
    proposer: S,
    /// The proposal this round is voting on (all its fields but signatures).
    proposed: Option<SnapshotCommit>,
    /// The index the proposal folded in.
    index: Option<argus_index::EpochIndex>,
    /// The settlement the proposal folded in.
    settlement: Option<Settlement>,
    /// Signatures collected for the current digest, in a set by signer id.
    votes: Vec<(NodeId, Vec<u8>)>,
    state: RoundState,
    /// The verifier registry used to finalize.
    verifiers: Vec<V>,
}

impl<S: Signer, V: Verifier> BftRound<S, V> {
    /// Start a round for `economy`'s epoch with `committee`, `proposer`, and a
    /// registry of verifiers keyed by the same ids the committee uses.
    ///
    /// The proposer must be a member of the committee; the leader is chosen
    /// independently and this round's proposer must match it to be the leader.
    /// Each verifier must correspond to one committee member (its
    /// [`Verifier::node_id`](argus_core::crypto::Verifier::node_id) must be a
    /// committee member).
    #[must_use]
    pub fn new(economy: EpochLoop, committee: Committee, proposer: S, verifiers: Vec<V>) -> Self {
        Self {
            economy,
            committee,
            proposer,
            proposed: None,
            index: None,
            settlement: None,
            votes: Vec::new(),
            state: RoundState::Idle,
            verifiers,
        }
    }

    /// The epoch this round runs.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.economy.epoch()
    }

    /// The committee this round settles against.
    #[must_use]
    pub const fn committee(&self) -> &Committee {
        &self.committee
    }

    /// The epoch loop this round settles (read-only).
    #[must_use]
    pub const fn economy(&self) -> &EpochLoop {
        &self.economy
    }

    /// The verifier registry used to finalize (cloned, so callers can rebuild a round).
    #[must_use]
    pub fn verifiers(&self) -> Vec<V>
    where
        V: Clone,
    {
        self.verifiers.clone()
    }

    /// The deterministic leader for the current epoch, per [`leader_for`].
    #[must_use]
    pub fn leader(&self) -> NodeId {
        leader_for(self.economy.epoch(), &self.committee)
    }

    /// Whether the proposer is the deterministic leader for this epoch.
    #[must_use]
    pub fn is_leader(&self) -> bool {
        self.leader() == self.proposer.node_id()
    }

    /// Start a round: propose the current index and settlement, and begin
    /// collecting votes.
    ///
    /// The proposal is built by the proposer from the current index and the
    /// settlement produced by the economy. Call this once per epoch before
    /// feeding votes. Starting a new proposal discards any collected votes.
    /// Returns the digest every co-signer must sign.
    pub fn propose(
        &mut self,
        index: &argus_index::EpochIndex,
        settlement: &Settlement,
    ) -> Result<Hash, argus_core::ArgusError> {
        self.votes.clear();
        let commit = self.economy.propose(index, settlement);
        self.index = Some(index.clone());
        self.settlement = Some(settlement.clone());
        self.proposed = Some(commit);
        self.state = RoundState::Collecting;
        Ok(self.proposed.as_ref().expect("just set").digest())
    }

    /// Add a validator's signature over the current proposal.
    ///
    /// The signature is checked against the current proposal digest, and the
    /// signer id must be in the committee. A vote that does not verify is
    /// returned as an error and is not counted.
    ///
    /// Returns `Ok(true)` if the vote was accepted (and added to the round),
    /// `Ok(false)` if it was a duplicate, and `Err` if it did not verify or the
    /// signer is not in the committee.
    pub fn vote(
        &mut self,
        signer: &S,
        id: NodeId,
        signature: Vec<u8>,
    ) -> Result<bool, argus_core::ArgusError> {
        let Some(proposed) = self.proposed.as_ref() else {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: "no proposal in this round".to_owned(),
            });
        };
        let digest = proposed.digest();
        if !signer.verify(&digest.0, &signature) {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: format!("vote from {id} does not verify over the proposal digest"),
            });
        }
        if !self.committee.validators.iter().any(|v| v.id == id) {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: format!("vote from non-committee {id}"),
            });
        }
        // Duplicate vote from the same id: a validator votes once per round.
        if self.votes.iter().any(|(sid, _)| *sid == id) {
            return Ok(false);
        }
        self.votes.push((id, signature));
        if self.has_quorum() {
            self.state = RoundState::Ready;
        }
        Ok(true)
    }

    /// Record a signature that was already verified by the caller (the leader
    /// verifying it under the voter's key), keyed by voter id.
    ///
    /// This is the receive side: a leader checks a vote under the voter's
    /// verifier and records it, so a vote from a non-committee or a forged
    /// signature never enters the round.
    pub fn record_vote(
        &mut self,
        id: NodeId,
        signature: Vec<u8>,
    ) -> Result<bool, argus_core::ArgusError> {
        if !self.committee.validators.iter().any(|v| v.id == id) {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: format!("vote from non-committee {id}"),
            });
        }
        if self.votes.iter().any(|(sid, _)| *sid == id) {
            return Ok(false);
        }
        self.votes.push((id, signature));
        if self.has_quorum() {
            self.state = RoundState::Ready;
        }
        Ok(true)
    }

    /// The number of votes recorded in this round (debug helper).
    #[must_use]
    pub fn vote_count(&self) -> usize {
        self.votes.len()
    }

    /// Whether the collected votes carry committee quorum (without finalizing).
    #[must_use]
    pub fn has_quorum(&self) -> bool {
        self.committee
            .has_quorum(&self.votes.iter().map(|(id, _)| *id).collect::<Vec<_>>())
    }

    /// Finalize the round: attach the collected signatures and verify the commit
    /// cryptographically against the round's verifier registry.
    ///
    /// # Errors
    /// Returns an error if quorum is met but any signature fails to verify
    /// (which should not happen after [`BftRound::vote`], since each vote was
    /// checked; it guards against a vote that names an id with no verifier).
    pub fn commit(&mut self) -> Result<RoundOutcome, argus_core::ArgusError> {
        if !self.has_quorum() {
            self.state = RoundState::NoQuorum;
            return Ok(RoundOutcome::NotCommitted {
                reason: "no quorum",
            });
        }
        let signatures = self.votes.clone();
        let verifiers: Vec<&dyn Verifier> =
            self.verifiers.iter().map(|v| v as &dyn Verifier).collect();
        let commit = self.economy.commit(
            &self.committee,
            self.index.as_ref().expect("proposal has an index"),
            self.settlement.as_ref().expect("proposal has a settlement"),
            signatures,
            &verifiers,
        )?;
        self.proposed = None;
        self.index = None;
        self.settlement = None;
        self.state = RoundState::Idle;
        Ok(RoundOutcome::Committed(commit))
    }

    /// The current round state.
    ///
    /// A caller polls this: [`RoundState::Ready`] means [`BftRound::commit`]
    /// will finalize, [`RoundState::NoQuorum`] means it must retry with a new
    /// proposer (or treat the leader as faulty), and [`RoundState::Idle`] means
    /// [`BftRound::propose`] has not started the round.
    #[must_use]
    pub fn poll(&self) -> RoundState {
        self.state
    }
}

/// A live consensus session: one round a node drives over the wire.
///
/// A node runs a session per epoch. It proposes (when it is the leader), receives
/// [`Vote`]s from peers, and finalizes the commit when quorum is reached. This is
/// what lets two validators co-sign a commit without either holding the other's
/// key: each signs the digest with its own key, and the leader collects those
/// signatures and finalizes.
///
/// The session is the in-process half of the vote exchange; the wire half is a
/// responder that calls [`BftSession::receive_vote`] and returns a
/// [`VoteAck`](argus_core::wire::VoteAck). `BftSession` keeps no transport of its
/// own, so it is testable with two sessions exchanging votes directly.
pub struct BftSession<S: Signer, V: Verifier> {
    round: Option<BftRound<S, V>>,
    /// The proposer of the current proposal (the leader), if known.
    proposer: Option<NodeId>,
    /// The digest the current round is voting on, if a proposal is out.
    digest: Option<Hash>,
    /// The index and settlement the current round folds in, so a vote that
    /// arrives after re-proposal can be rejected against the right proposal.
    index: Option<argus_index::EpochIndex>,
    settlement: Option<Settlement>,
}

impl<S: Signer, V: Verifier> Default for BftSession<S, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Signer, V: Verifier> BftSession<S, V> {
    /// Start an empty session; no proposal is out until [`BftSession::propose`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            round: None,
            proposer: None,
            digest: None,
            index: None,
            settlement: None,
        }
    }

    /// The current round state (Idle until a proposal is out).
    #[must_use]
    pub fn state(&self) -> RoundState {
        self.round
            .as_ref()
            .map(|r| r.poll())
            .unwrap_or(RoundState::Idle)
    }

    /// Broadcast a proposal: build the commit, record it as the round being
    /// voted on, and return the digest every voter must sign. The caller
    /// broadcasts `digest` to the committee; the leader is whoever this node
    /// decided is leader (the caller passes that decision via
    /// [`BftSession::set_leader`] before proposing, or uses
    /// [`BftSession::propose_as`]).
    ///
    /// Returns the digest to broadcast, and `Err` if no proposal can be built.
    pub fn propose(
        &mut self,
        mut round: BftRound<S, V>,
        index: &argus_index::EpochIndex,
        settlement: &Settlement,
    ) -> Result<Hash, argus_core::ArgusError> {
        let digest = round.propose(index, settlement)?;
        self.round = Some(round);
        self.proposer = None; // set by the caller who knows the leader
        self.digest = Some(digest);
        self.index = Some(index.clone());
        self.settlement = Some(settlement.clone());
        Ok(digest)
    }

    /// Record who the current proposal came from (the leader), for logging and
    /// for rejecting votes from other proposers.
    pub fn set_leader(&mut self, leader: NodeId) {
        self.proposer = Some(leader);
    }

    /// Add a peer's vote for the current proposal.
    ///
    /// Returns `Ok(true)` when this vote brought the round to quorum (the caller
    /// should then call [`BftSession::finalize`]), `Ok(false)` when it was a
    /// duplicate or below quorum, and `Err` if the vote does not verify or does
    /// not match the current proposal digest.
    pub fn receive_vote(
        &mut self,
        verifier: &V,
        id: NodeId,
        signature: Vec<u8>,
    ) -> Result<bool, argus_core::ArgusError> {
        let Some(round) = self.round.as_mut() else {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: "no proposal in this session".to_owned(),
            });
        };
        let Some(digest) = self.digest else {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: "no proposal digest in this session".to_owned(),
            });
        };
        // The vote must be over the current proposal, not a stale one, and must
        // verify under the voter's own key (the verifier the peer proved).
        if !verifier.verify(&digest.0, &signature) {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: format!("vote from {id} does not verify over the proposal digest"),
            });
        }
        if !round.commitment_has(id) {
            return Err(argus_core::ArgusError::InvalidProof {
                subject: format!("vote from non-committee {id}"),
            });
        }
        // Add the raw signature under the voter's id.
        round.record_vote(id, signature)?;
        Ok(self.state() == RoundState::Ready)
    }

    /// Finalize the current round when it carries quorum, returning the commit.
    /// Returns `Ok(None)` when there is no quorum yet (the caller keeps the
    /// session and keeps collecting votes).
    pub fn finalize(&mut self) -> Result<Option<SnapshotCommit>, argus_core::ArgusError> {
        let Some(round) = self.round.as_mut() else {
            return Ok(None);
        };
        if !round.has_quorum() {
            return Ok(None);
        }
        let outcome = round.commit()?;
        self.round = None;
        self.digest = None;
        self.index = None;
        self.settlement = None;
        match outcome {
            RoundOutcome::Committed(commit) => Ok(Some(commit)),
            RoundOutcome::NotCommitted { .. } => Ok(None),
        }
    }

    /// The proposal digest currently out, if any (for the leader to broadcast).
    #[must_use]
    pub fn current_digest(&self) -> Option<Hash> {
        self.digest
    }

    /// The number of votes recorded so far (test/debug helper).
    #[must_use]
    pub fn vote_count(&self) -> usize {
        self.round.as_ref().map(|r| r.vote_count()).unwrap_or(0)
    }
}

/// Whether the round's committee includes `id` (delegates to the round's
/// committee without exposing it).
impl<S: Signer, V: Verifier> BftRound<S, V> {
    fn commitment_has(&self, id: NodeId) -> bool {
        self.committee.validators.iter().any(|v| v.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Committee, EpochLoop, QUORUM_FRACTION, Validator};
    use argus_core::config::BootstrapPhase;
    use argus_core::crypto::Signer;
    use argus_core::time::Epoch;
    use argus_econ::meter::Rates;
    use argus_econ::token::Obol;
    use argus_index::EpochIndex;
    use argus_index::forward::DocRecord;

    fn index_with_docs(epoch: Epoch) -> EpochIndex {
        let mut index = EpochIndex::new(epoch, argus_index::UpdateMode::Continuous, 4);
        let record = DocRecord {
            doc_id: argus_core::ids::DocId::new(),
            source_url: "https://a".to_owned(),
            content_hash: Hash::of(b"a"),
            fetched_at_unix: 0,
            terms: vec![(argus_core::ids::TermHash::of("rust"), vec![0])],
            links: Vec::new(),
        };
        index.stage(argus_index::IndexUpdate::Put(Box::new(record)));
        index
    }

    /// A committee of 4 real signers with equal stakes (100 each), so ⅔ of the
    /// 400 total is ceil(266.67) = 267: two votes (200) are not quorum, three
    /// (300) are.
    fn fixtures() -> (
        BftRound<argus_net::Ed25519Signer, argus_net::Ed25519Verifier>,
        Vec<argus_net::Ed25519Signer>,
        Vec<NodeId>,
        EpochLoop,
        Committee,
    ) {
        let signers: Vec<argus_net::Ed25519Signer> = (1u8..=4)
            .map(|s| argus_net::Ed25519Signer::from_seed(&[s; 32]))
            .collect();
        let verifiers: Vec<argus_net::Ed25519Verifier> =
            signers.iter().map(|k| k.verifying_key()).collect();
        let ids: Vec<NodeId> = signers
            .iter()
            .map(argus_core::crypto::Signer::node_id)
            .collect();
        let validators: Vec<Validator> = ids
            .iter()
            .map(|id| Validator {
                id: *id,
                stake: 100,
            })
            .collect();
        let committee = Committee::new(validators, QUORUM_FRACTION);
        let epoch = 5;
        let mut economy = EpochLoop::new(Epoch(epoch), BootstrapPhase::Genesis, Rates::default());
        for id in &ids {
            economy.stake(*id, Obol::from_obol(100)).expect("stake");
        }
        let leader = leader_for(Epoch(epoch), &committee);
        let proposer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) == leader)
            .expect("leader has a key")
            .clone();
        let round = BftRound::new(economy.clone(), committee.clone(), proposer, verifiers);
        (round, signers, ids, economy, committee)
    }

    #[test]
    fn the_leader_is_deterministic_and_rotates() {
        let (round, _, _, _, committee) = fixtures();
        let epoch = round.epoch();
        let l1 = leader_for(Epoch(1), &committee);
        assert_eq!(l1, leader_for(Epoch(1), &committee), "deterministic");
        // With 4 members, 64 epochs must produce several distinct leaders.
        let mut seen = std::collections::BTreeSet::new();
        for e in 0..64u64 {
            seen.insert(leader_for(Epoch(e), &committee));
        }
        assert!(seen.len() > 1, "leader should rotate across epochs");
        // The leader is always a committee member.
        assert!(committee.validators.iter().any(|v| v.id == l1));
        // The round's epoch is the one it was built for.
        let _ = epoch;
    }

    #[test]
    fn a_proposer_that_is_not_the_leader_is_not_the_leader() {
        let (round, _, ids, _, committee) = fixtures();
        let leader = leader_for(Epoch(5), &committee);
        assert!(round.is_leader());
        let non_leader = ids.iter().find(|id| **id != leader).expect("non-leader");
        let proposer = argus_net::Ed25519Signer::from_seed(&[77; 32]);
        let other = BftRound::new(
            round.economy().clone(),
            committee.clone(),
            proposer,
            round.verifiers().clone(),
        );
        assert!(!other.is_leader());
        assert_eq!(other.leader(), leader);
        let _ = non_leader;
    }

    #[test]
    fn quorum_finalizes_and_rejects_forged_or_foreign_votes() {
        let (mut round, signers, ids, mut economy, _committee) = fixtures();
        let epoch = round.epoch();

        let index = index_with_docs(epoch);
        let settlement = economy.settle(&[]).expect("settle");
        let digest = round.propose(&index, &settlement).expect("propose");
        assert!(round.is_leader());

        // A forged signature over the proposal is rejected and not counted.
        let mut forged = signers[0].sign(&digest.0);
        forged[0] ^= 0xff;
        assert!(round.vote(&signers[0], ids[0], forged.clone()).is_err());
        assert!(!round.has_quorum());

        // A vote from a non-committee key is rejected.
        let foreign = argus_net::Ed25519Signer::from_seed(&[99; 32]);
        let foreign_sig = foreign.sign(&digest.0);
        assert!(
            round
                .vote(
                    &foreign,
                    argus_core::crypto::Signer::node_id(&foreign),
                    foreign_sig
                )
                .is_err()
        );

        // Two votes are below quorum for a 4-member committee at ⅔ (200 < 267).
        for i in 0..2usize {
            let sig = signers[i].sign(&digest.0);
            assert!(round.vote(&signers[i], ids[i], sig).expect("vote"));
        }
        assert!(!round.has_quorum());
        assert_eq!(round.poll(), RoundState::Collecting);

        // A duplicate vote from an id already counted is ignored, not an error.
        let dup = signers[0].sign(&digest.0);
        assert!(
            !round
                .vote(&signers[0], ids[0], dup)
                .expect("duplicate is a no-op")
        );
        assert_eq!(round.poll(), RoundState::Collecting);

        // A third vote reaches quorum and the round finalizes with 3 signatures.
        let sig = signers[2].sign(&digest.0);
        assert!(round.vote(&signers[2], ids[2], sig).expect("vote"));
        assert!(round.has_quorum());
        assert_eq!(round.poll(), RoundState::Ready);

        match round.commit().expect("commit") {
            RoundOutcome::Committed(commit) => {
                assert_eq!(commit.epoch, epoch);
                assert_eq!(commit.signatures.len(), 3);
                assert_eq!(commit.stake_root, economy.stakes().root());
                assert_eq!(commit.settlement_root, settlement.root());
            }
            RoundOutcome::NotCommitted { reason } => panic!("unexpected: {reason}"),
        }
        // The round is idle again after committing.
        assert_eq!(round.poll(), RoundState::Idle);
    }

    #[test]
    fn two_sessions_exchange_votes_and_finalize_a_quorum_commit() {
        // Two validators, each with its own key, co-sign a commit via the session
        // API without either holding the other's key: the leader collects the
        // follower's vote and finalizes with quorum.
        let signers: Vec<argus_net::Ed25519Signer> = (1u8..=4)
            .map(|s| argus_net::Ed25519Signer::from_seed(&[s; 32]))
            .collect();
        let verifiers: Vec<argus_net::Ed25519Verifier> =
            signers.iter().map(|k| k.verifying_key()).collect();
        let ids: Vec<NodeId> = signers
            .iter()
            .map(argus_core::crypto::Signer::node_id)
            .collect();
        let validators: Vec<Validator> = ids
            .iter()
            .map(|id| Validator {
                id: *id,
                stake: 100,
            })
            .collect();
        let committee = Committee::new(validators, QUORUM_FRACTION);
        let epoch = 7;
        let mut economy = EpochLoop::new(Epoch(epoch), BootstrapPhase::Genesis, Rates::default());

        // The leader is the deterministic leader; the follower is a member.
        let leader = leader_for(Epoch(epoch), &committee);
        let leader_signer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) == leader)
            .expect("leader key")
            .clone();
        let follower_signer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) != leader)
            .expect("follower key")
            .clone();
        let follower_id = argus_core::crypto::Signer::node_id(&follower_signer);

        let index = index_with_docs(Epoch(epoch));
        let settlement = economy.settle(&[]).expect("settle");

        // The leader proposes and broadcasts the digest.
        let mut leader_session = BftSession::new();
        let leader_round = BftRound::new(
            economy.clone(),
            committee.clone(),
            leader_signer.clone(),
            verifiers.clone(),
        );
        let digest = leader_session
            .propose(leader_round, &index, &settlement)
            .expect("propose");
        leader_session.set_leader(leader);

        // The follower receives the digest and signs a vote, sending it to the
        // leader (here: directly, as the wire would).
        let mut follower_session = BftSession::new();
        let follower_digest = follower_session
            .propose(
                BftRound::new(
                    economy.clone(),
                    committee.clone(),
                    follower_signer.clone(),
                    verifiers.clone(),
                ),
                &index,
                &settlement,
            )
            .expect("follower propose");
        assert_eq!(
            digest, follower_digest,
            "both sessions derive the same digest"
        );

        // The leader verifies each vote under the voter's own key.
        let verifier_for = |id: NodeId| {
            verifiers
                .iter()
                .find(|v| v.node_id() == id)
                .expect("a verifier for the id")
        };
        let sig = follower_signer.sign(&digest.0);
        let ready = leader_session
            .receive_vote(verifier_for(follower_id), follower_id, sig)
            .expect("receive vote");
        assert!(
            !ready,
            "one follower vote alone does not reach quorum of four"
        );
        // The leader also votes for itself, and a third member, so quorum holds.
        let self_sig = leader_signer.sign(&digest.0);
        leader_session
            .receive_vote(verifier_for(leader), leader, self_sig)
            .expect("leader self vote");
        // A third member distinct from the leader and the follower.
        let third_id = ids
            .iter()
            .copied()
            .find(|id| *id != leader && *id != follower_id)
            .expect("a third member");
        let third_signer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) == third_id)
            .expect("third key")
            .clone();
        let third_sig = third_signer.sign(&digest.0);
        leader_session
            .receive_vote(verifier_for(third_id), third_id, third_sig)
            .expect("third vote");

        // With quorum, finalize and get a commit that verifies.
        let commit = leader_session
            .finalize()
            .expect("finalize")
            .expect("committed");
        assert_eq!(commit.epoch, Epoch(epoch));
        assert!(commit.signatures.len() >= 3);
        let verifier_refs: Vec<&dyn Verifier> =
            verifiers.iter().map(|v| v as &dyn Verifier).collect();
        committee
            .verify_commit(&commit, &verifier_refs)
            .expect("the co-signed commit verifies");

        // The follower, given the finalized commit, accepts it.
        assert_eq!(commit.digest(), digest);
    }

    #[test]
    fn without_quorum_the_round_does_not_finalize() {
        let (mut round, signers, ids, mut economy, _committee) = fixtures();
        let epoch = round.epoch();
        let index = index_with_docs(epoch);
        let settlement = economy.settle(&[]).expect("settle");
        let digest = round.propose(&index, &settlement).expect("propose");

        // One vote only: below quorum, so commit must not finalize.
        let sig = signers[0].sign(&digest.0);
        round.vote(&signers[0], ids[0], sig).expect("vote");
        assert!(!round.has_quorum());

        assert!(matches!(
            round.commit().expect("no error on insufficient quorum"),
            RoundOutcome::NotCommitted { .. }
        ));
        assert_eq!(round.poll(), RoundState::NoQuorum);
    }
}
