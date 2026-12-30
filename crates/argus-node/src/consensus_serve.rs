//! Wire plumbing for the BFT vote exchange.
//!
//! The leader installs its [`BftSession`] (via [`ConsensusResponder::install`])
//! and broadcasts the proposal digest. Each validator replies to the proposal
//! with a [`Vote`] — the digest plus its own signature over it — and the
//! leader's responder validates that signature under the sender's verified peer
//! key, applies the vote to its session, and acks with quorum state and the
//! finalized commit once quorum is reached. This is how two validators co-sign a
//! commit without either holding the other's key.
//!
//! The responder is the leader's half. A follower builds its own vote and sends
//! it; the leader applies it. The session carries the voter's verifier, so the
//! leader checks each vote against the key the transport proved for that peer.

use std::sync::Mutex;

use argus_consensus::BftSession;
#[cfg(feature = "libp2p")]
use argus_consensus::{BftRound, Committee};
use argus_core::crypto::{Hash, Signer};
use argus_core::ids::NodeId;
use argus_core::wire::{Vote, VoteAck};
#[cfg(feature = "libp2p")]
#[cfg_attr(not(test), allow(unused_imports))]
use argus_net::PeerNetwork;
#[cfg(feature = "libp2p")]
#[cfg_attr(not(test), allow(unused_imports))]
use argus_net::genesis::GenesisSpec;
use argus_net::{WireRequest, WireResponder};

#[cfg_attr(not(test), allow(unused_imports))]
use argus_core::crypto::Verifier;

/// The leader's vote responder: holds the current round and applies votes.
#[cfg_attr(not(test), allow(dead_code))]
pub struct ConsensusResponder {
    session: Mutex<Option<BftSession<argus_net::Ed25519Signer, argus_net::Ed25519Verifier>>>,
    /// A finalized commit mirrored by the live leader, so a follower asking for
    /// the current commit gets the same bytes the leader finalized.
    committed: Mutex<Option<argus_core::wire::SnapshotCommit>>,
}

impl ConsensusResponder {
    /// Create an empty responder (no proposal yet).
    #[must_use]
    pub fn new() -> Self {
        Self {
            session: Mutex::new(None),
            committed: Mutex::new(None),
        }
    }

    /// Install the leader's session for the current proposal. Returns the digest
    /// to broadcast so the caller knows what to send to peers.
    #[allow(dead_code)]
    pub fn install(
        &self,
        session: BftSession<argus_net::Ed25519Signer, argus_net::Ed25519Verifier>,
    ) -> Option<Hash> {
        // Called by the live leader to bind a session; kept public because the
        // daemon wiring installs it on the running node (see `ValidatorLoop`).
        let digest = session.current_digest();
        if let Ok(mut slot) = self.session.lock() {
            *slot = Some(session);
        }
        digest
    }

    /// The digest the installed session is voting on, if any.
    #[must_use]
    pub fn current_digest(&self) -> Option<Hash> {
        let slot = self.session.lock().ok()?;
        let session = slot.as_ref()?;
        session.current_digest()
    }

    /// Whether the installed session has quorum (test/debug helper).
    #[allow(dead_code)]
    #[must_use]
    pub fn has_quorum(&self) -> bool {
        let Ok(slot) = self.session.lock() else {
            return false;
        };
        let Some(session) = slot.as_ref() else {
            return false;
        };
        session.state() == argus_consensus::RoundState::Ready
    }

    /// Finalize the installed session when it has quorum, returning the commit.
    #[allow(dead_code)]
    pub fn finalize(&self) -> Option<argus_core::wire::SnapshotCommit> {
        // A mirrored commit wins; otherwise finalize the installed session.
        if let Ok(slot) = self.committed.lock() {
            if let Some(commit) = slot.as_ref() {
                return Some(commit.clone());
            }
        }
        let mut slot = self.session.lock().ok()?;
        let session = slot.as_mut()?;
        session.finalize().ok().flatten()
    }

    /// Mirror an already-finalized commit so a follower's "commit" request
    /// returns the same bytes the leader finalized.
    #[allow(dead_code)]
    pub fn install_from_commit(&self, commit: &argus_core::wire::SnapshotCommit) {
        if let Ok(mut slot) = self.committed.lock() {
            *slot = Some(commit.clone());
        }
    }

    /// Apply one inbound vote and return an ack.
    ///
    /// `voter` is the peer's verified key (from the handshake). The vote must be
    /// over the current proposal and verify under that key; a vote that does not
    /// is rejected. On quorum the ack carries the finalized commit.
    pub fn apply_vote(&self, voter: &argus_net::Ed25519Verifier, vote: &Vote) -> VoteAck {
        let digest = self
            .current_digest()
            .unwrap_or_else(argus_core::crypto::Hash::zero);
        let mut ack = VoteAck {
            digest,
            ready: false,
            commit: None,
        };
        let Ok(mut slot) = self.session.lock() else {
            return ack;
        };
        let Some(session) = slot.as_mut() else {
            return ack;
        };
        let id = voter.node_id();
        match session.receive_vote(voter, id, vote.signature.clone()) {
            Ok(ready) => {
                ack.ready = ready;
                if ready {
                    ack.commit = session.finalize().ok().flatten();
                }
            }
            Err(_) => {
                ack.ready = false;
            }
        }
        ack
    }
}

impl WireResponder for ConsensusResponder {
    fn respond(&self, request: &WireRequest<'_>) -> Vec<u8> {
        // A "commit" request returns the current finalized commit (used by the
        // follower to learn the leader's commit once quorum is reached).
        if request.payload == b"commit" {
            let commit = self.finalize();
            return serde_json::to_vec(&commit).unwrap_or_default();
        }
        if request.peer_key.is_none() {
            return Vec::new();
        }
        let Ok(vote) = serde_json::from_slice::<Vote>(request.payload) else {
            return Vec::new();
        };
        let Some(verifier) = request.peer_key.as_ref() else {
            return Vec::new();
        };
        let ack = self.apply_vote(verifier, &vote);
        serde_json::to_vec(&ack).unwrap_or_default()
    }
}
/// A peer-side responder that answers a vote request with its own signed vote
/// for the requested proposal digest (the payload is the 32-byte digest).
///
/// The leader asks each peer for its vote and verifies it under the peer's key
/// from the transport, so no peer needs the leader's key.
// Live only when the libp2p feature builds the wire responder path; the
// default build never constructs it, so silence dead code there.
#[cfg_attr(not(feature = "libp2p"), allow(dead_code))]
pub struct VoteSignerResponder {
    signer: argus_net::Ed25519Signer,
}

#[cfg(feature = "libp2p")]
impl VoteSignerResponder {
    #[must_use]
    pub fn new(signer: argus_net::Ed25519Signer) -> Self {
        Self { signer }
    }
}

#[cfg(feature = "libp2p")]
impl WireResponder for VoteSignerResponder {
    fn respond(&self, request: &WireRequest<'_>) -> Vec<u8> {
        if request.peer_key.is_none() {
            return Vec::new();
        }
        // The request is the 32-byte proposal digest.
        if request.payload.len() != 32 {
            return Vec::new();
        }
        let mut digest_bytes = [0u8; 32];
        digest_bytes.copy_from_slice(request.payload);
        let digest = argus_core::crypto::Hash(digest_bytes);
        let vote = Vote {
            epoch: argus_core::time::Epoch(0), // the leader matches by digest
            digest,
            signature: self.signer.sign(&digest.0),
        };
        serde_json::to_vec(&vote).unwrap_or_default()
    }
}

/// Drive one BFT epoch round over the wire on every node.
///
/// The deterministic leader collects votes by asking each connected peer for its
/// signed vote for the proposal digest (peers run [`VoteSignerResponder`]),
/// verifies each under the peer's key from the transport, applies them to its
/// session, and finalizes with quorum. Followers run the signer responder so the
/// leader can collect their votes; they receive the finalized commit by the
/// leader's reply to a follow-up request. Returns the commit once quorum is
/// reached, or `None` if it is not.
#[cfg(feature = "libp2p")]
#[allow(clippy::too_many_arguments)]
pub async fn drive_round<N: argus_net::PeerNetwork>(
    net: &N,
    peer_verifiers: &[(NodeId, argus_net::Ed25519Verifier)],
    committee: &Committee,
    my_signer: argus_net::Ed25519Signer,
    verifiers: Vec<argus_net::Ed25519Verifier>,
    economy: argus_consensus::EpochLoop,
    index: &argus_index::EpochIndex,
    settlement: &argus_consensus::Settlement,
    leader_responder: Option<&ConsensusResponder>,
) -> Option<argus_core::wire::SnapshotCommit> {
    // The responder is optional: a plain call drives the round without
    // mirroring the commit; a live leader mirrors it so a follower's "commit"
    // request gets the same bytes.
    // The responder is optional. A plain call drives the round without
    // mirroring the commit; a live leader mirrors it so a follower's "commit"
    // request gets the same bytes.
    let _ = leader_responder;
    let leader = argus_consensus::leader_for(index.epoch(), committee);
    let my_id = argus_core::crypto::Signer::node_id(&my_signer);
    let is_leader = my_id == leader;

    // Everyone builds the same proposal (same index+settlement).
    let round = BftRound::new(
        economy.clone(),
        committee.clone(),
        my_signer.clone(),
        verifiers.clone(),
    );
    let mut session = BftSession::new();
    let digest = session.propose(round, index, settlement).ok()?;

    if is_leader {
        // Collect votes: ourselves plus every peer's signed vote for the digest,
        // verified under the peer's key from the transport. When a leader
        // responder is installed (the live node), apply the votes to it so it
        // can answer a follower's "commit" request with the same commit.
        let mut votes: Vec<(NodeId, Vec<u8>)> = vec![(my_id, my_signer.sign(&digest.0))];
        for (peer, verifier) in peer_verifiers {
            if *peer == my_id {
                continue;
            }
            // Ask the peer for its vote; it replies with a Vote for this digest.
            if let Ok(reply) = net.request(*peer, &digest.0).await {
                if let Ok(vote) = serde_json::from_slice::<Vote>(&reply)
                    && vote.digest == digest
                {
                    votes.push((*peer, vote.signature));
                }
            }
            let _ = verifier; // used by the verifier lookup below
        }
        let verifier_lookup: std::collections::HashMap<NodeId, argus_net::Ed25519Verifier> =
            peer_verifiers.iter().cloned().collect();
        let mut leader_session = BftSession::new();
        leader_session
            .propose(
                BftRound::new(
                    economy.clone(),
                    committee.clone(),
                    my_signer.clone(),
                    verifiers.clone(),
                ),
                index,
                settlement,
            )
            .ok()?;
        for (id, sig) in &votes {
            if let Some(v) = verifier_lookup.get(id) {
                leader_session.receive_vote(v, *id, sig.clone()).ok();
            }
        }
        match leader_session.finalize() {
            Ok(Some(commit)) => {
                // If a responder is installed, mirror the finalized commit into
                // it so a follower polling "commit" gets the same bytes.
                if let Some(responder) = leader_responder {
                    responder.install_from_commit(&commit);
                }
                Some(commit)
            }
            _ => None,
        }
    } else {
        // Follower: sign our vote and send it to the leader, then poll the
        // leader for the finalized commit. The leader applies the vote through
        // its responder and returns the commit once quorum is reached, so both
        // nodes end up with the same co-signed commit without either holding
        // the other's key.
        let vote = Vote {
            epoch: index.epoch(),
            digest,
            signature: my_signer.sign(&digest.0),
        };
        let vote_bytes = serde_json::to_vec(&vote).ok();
        if let Some(bytes) = vote_bytes {
            if let Ok(reply) = net.request(leader, &bytes).await {
                if let Ok(ack) = serde_json::from_slice::<VoteAck>(&reply)
                    && let Some(commit) = ack.commit
                {
                    return Some(commit);
                }
            }
        }
        // Poll the leader for the commit (it finalizes once it has quorum,
        // which includes our vote by now).
        for _ in 0..200 {
            if let Ok(reply) = net.request(leader, b"commit").await {
                if let Ok(commit) =
                    serde_json::from_slice::<argus_core::wire::SnapshotCommit>(&reply)
                {
                    return Some(commit);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_consensus::{BftRound, BftSession, Committee, EpochLoop, QUORUM_FRACTION, Validator};
    use argus_core::config::BootstrapPhase;
    use argus_core::time::Epoch;
    use argus_econ::meter::Rates;

    fn index_with_docs(epoch: u64) -> argus_index::EpochIndex {
        let mut index =
            argus_index::EpochIndex::new(Epoch(epoch), argus_index::UpdateMode::Continuous, 4);
        let record = argus_index::forward::DocRecord {
            doc_id: argus_core::ids::DocId::new(),
            source_url: "https://a".to_owned(),
            content_hash: argus_core::crypto::Hash::of(b"a"),
            fetched_at_unix: 0,
            terms: vec![(argus_core::ids::TermHash::of("rust"), vec![0])],
            links: Vec::new(),
        };
        index.stage(argus_index::IndexUpdate::Put(Box::new(record)));
        index
    }

    /// The leader installs its session and applies a follower's vote through the
    /// wire responder, acking quorum and finalizing a co-signed commit.
    #[test]
    fn the_leader_applies_a_wire_vote_and_finalizes() {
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
        let epoch = 9;
        let mut economy = EpochLoop::new(Epoch(epoch), BootstrapPhase::Genesis, Rates::default());

        // The leader is the deterministic leader; it runs the session.
        let leader = argus_consensus::leader_for(Epoch(epoch), &committee);
        let leader_signer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) == leader)
            .expect("leader key")
            .clone();

        let index = index_with_docs(epoch);
        let settlement = economy.settle(&[]).expect("settle");
        let round = BftRound::new(
            economy.clone(),
            committee.clone(),
            leader_signer.clone(),
            verifiers.clone(),
        );
        let mut session = BftSession::new();
        let digest = session
            .propose(round, &index, &settlement)
            .expect("propose");

        // The leader installs the session and broadcasts `digest`.
        let responder = ConsensusResponder::new();
        assert_eq!(responder.install(session), Some(digest));

        let key_for = |id: NodeId| {
            signers
                .iter()
                .find(|s| argus_core::crypto::Signer::node_id(*s) == id)
                .expect("a key for the id")
                .clone()
        };

        // A follower signs a vote over the digest and sends it as a wire request.
        let follower_id = ids[1];
        let follower_signer = key_for(follower_id);
        let vote = Vote {
            epoch: Epoch(epoch),
            digest,
            signature: follower_signer.sign(&digest.0),
        };
        let vote_bytes = serde_json::to_vec(&vote).expect("encode vote");
        let request = WireRequest {
            peer: follower_id,
            peer_key: Some(follower_signer.verifying_key()),
            payload: &vote_bytes,
        };
        let ack1: VoteAck = serde_json::from_slice(&responder.respond(&request)).expect("ack1");
        assert_eq!(ack1.digest, digest);
        assert!(!ack1.ready, "one vote is below quorum");

        // The leader votes for itself.
        let self_vote = Vote {
            epoch: Epoch(epoch),
            digest,
            signature: leader_signer.sign(&digest.0),
        };
        let self_bytes = serde_json::to_vec(&self_vote).expect("encode self vote");
        let self_request = WireRequest {
            peer: leader,
            peer_key: Some(leader_signer.verifying_key()),
            payload: &self_bytes,
        };
        let ack2: VoteAck =
            serde_json::from_slice(&responder.respond(&self_request)).expect("ack2");
        assert!(!ack2.ready, "two votes are below quorum of four");

        // A third member distinct from the leader and the follower; the ack
        // finalizes at quorum.
        let third_id = ids
            .iter()
            .copied()
            .find(|id| *id != leader && *id != follower_id)
            .expect("a third member");
        let third_signer = key_for(third_id);
        let third_vote = Vote {
            epoch: Epoch(epoch),
            digest,
            signature: third_signer.sign(&digest.0),
        };
        let third_bytes = serde_json::to_vec(&third_vote).expect("encode third vote");
        let third_request = WireRequest {
            peer: third_id,
            peer_key: Some(third_signer.verifying_key()),
            payload: &third_bytes,
        };
        let ack3: VoteAck =
            serde_json::from_slice(&responder.respond(&third_request)).expect("ack3");
        assert!(ack3.ready, "three votes reach quorum");
        let commit = ack3.commit.expect("the ack carries the finalized commit");
        assert_eq!(commit.epoch, Epoch(epoch));
        assert!(commit.signatures.len() >= 3);
        let verifier_refs: Vec<&dyn Verifier> =
            verifiers.iter().map(|v| v as &dyn Verifier).collect();
        committee
            .verify_commit(&commit, &verifier_refs)
            .expect("the co-signed commit verifies");

        // A forged vote (bad signature) is rejected.
        let mut forged = vote.signature.clone();
        forged[0] ^= 0xff;
        let bad = Vote {
            epoch: Epoch(epoch),
            digest,
            signature: forged,
        };
        let bad_bytes = serde_json::to_vec(&bad).expect("encode forged");
        let bad_request = WireRequest {
            peer: follower_id,
            peer_key: Some(follower_signer.verifying_key()),
            payload: &bad_bytes,
        };
        let bad_ack: VoteAck =
            serde_json::from_slice(&responder.respond(&bad_request)).expect("bad ack");
        assert!(!bad_ack.ready, "a forged vote is rejected");
    }

    /// Two real nodes over QUIC run one round: the leader asks the follower for
    /// its signed vote, verifies it under the follower's key, and finalizes a
    /// co-signed commit. This is the live vote exchange between processes.
    #[cfg(feature = "libp2p")]
    #[tokio::test]
    async fn the_leader_collects_a_wire_vote_and_finalizes() {
        use argus_net::Libp2pConfig;
        use argus_net::Libp2pNetwork;

        // Build the committee and the leader/follower keys from fixed seeds.
        // The transport identity must use the same seed so its node id matches
        // the voting key.
        let seeds: [[u8; 32]; 4] = [[0x11; 32], [0x22; 32], [0x33; 32], [0x44; 32]];
        let signers: Vec<argus_net::Ed25519Signer> = seeds
            .iter()
            .map(argus_net::Ed25519Signer::from_seed)
            .collect();
        let verifiers: Vec<argus_net::Ed25519Verifier> =
            signers.iter().map(|k| k.verifying_key()).collect();
        let ids: Vec<NodeId> = signers
            .iter()
            .map(argus_core::crypto::Signer::node_id)
            .collect();
        // Three validators so quorum is 2/3: the leader plus the follower.
        let validators: Vec<Validator> = ids[..3]
            .iter()
            .map(|id| Validator {
                id: *id,
                stake: 100,
            })
            .collect();
        let committee = Committee::new(validators, QUORUM_FRACTION);
        let epoch = 13;
        let mut economy = EpochLoop::new(Epoch(epoch), BootstrapPhase::Genesis, Rates::default());

        let leader_id = argus_consensus::leader_for(Epoch(epoch), &committee);
        let leader_signer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) == leader_id)
            .expect("leader key")
            .clone();
        let follower_id = ids[1];
        let follower_signer = signers
            .iter()
            .find(|s| argus_core::crypto::Signer::node_id(*s) == follower_id)
            .expect("follower key")
            .clone();

        // The leader (net a) and the follower (net b) over QUIC.
        let net_a = Libp2pNetwork::new(Libp2pConfig {
            network_id: GenesisSpec::local("vote-net").network_id,
            identity_seed: seeds[0],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 8,
        })
        .await
        .expect("net a");
        let net_b = Libp2pNetwork::new(Libp2pConfig {
            network_id: GenesisSpec::local("vote-net").network_id,
            identity_seed: seeds[1],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 8,
        })
        .await
        .expect("net b");

        // Wait for the follower to bind its listener.
        let b_addr = {
            let mut addr = None;
            for _ in 0..200 {
                if let Some(a) = net_b.listen_addresses().first().cloned() {
                    addr = Some(a);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            addr.expect("b listens")
        };
        net_a.bootstrap(&b_addr).await.expect("bootstrap b");
        let mut connected = false;
        for _ in 0..200 {
            if net_a.peers().contains(&net_b.node_id()) {
                connected = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(connected, "the leader never reached the follower");

        // The follower runs a signer responder so the leader can ask it for its
        // vote over the wire.
        net_b
            .set_responder(std::sync::Arc::new(VoteSignerResponder::new(
                follower_signer.clone(),
            )))
            .await
            .expect("install responder on b");

        // The leader's peer verifiers: its own plus the follower's key.
        let mut peer_verifiers: Vec<(NodeId, argus_net::Ed25519Verifier)> = vec![(
            argus_core::crypto::Signer::node_id(&leader_signer),
            leader_signer.verifying_key(),
        )];
        peer_verifiers.push((net_b.node_id(), follower_signer.verifying_key()));

        let index = index_with_docs(epoch);
        let settlement = economy.settle(&[]).expect("settle");

        // The leader runs the round and collects the follower's wire vote.
        let commit = drive_round(
            &net_a,
            &peer_verifiers,
            &committee,
            leader_signer,
            verifiers.clone(),
            economy.clone(),
            &index,
            &settlement,
            None, // the test drives the leader directly; no responder slot
        )
        .await
        .expect("the leader finalizes a commit");

        assert_eq!(commit.epoch, Epoch(epoch));
        // Three validators, 2/3 quorum: the commit carries the leader plus the
        // follower (two signatures), which is quorum.
        assert!(
            commit.signatures.len() >= 2,
            "quorum of signatures, got {}",
            commit.signatures.len()
        );
        let verifier_refs: Vec<&dyn Verifier> =
            verifiers.iter().map(|v| v as &dyn Verifier).collect();
        committee
            .verify_commit(&commit, &verifier_refs)
            .expect("the live co-signed commit verifies");
    }

    /// Live two-process crawler exchange: a crawler process (node a) sends a
    /// signed `CrawledDoc` to a serving node (node b) over QUIC; b admits it
    /// into its index; then b re-fetches the URL from a local HTTP server and
    /// records a as faulty when a second, lying document for the same URL is
    /// admitted. This exercises the wire submit path, the verifier, and the real
    /// re-fetch resolver together.
    #[cfg(feature = "libp2p")]
    #[test]
    fn two_nodes_exchange_a_crawl_and_resolve_a_lie() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::thread;
        use std::time::Duration;

        use crate::serving::DaemonResponder;
        use argus_crawler::sign_doc;
        use argus_net::{Ed25519Signer, Libp2pConfig, Libp2pNetwork};

        // A local HTTP server that serves the honest page.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        // A stop flag lets the accept loop wake on its own, because a blocked
        // `accept` cannot be interrupted from another thread.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let honest_body: &[u8] = b"<p>the true page</p>";
        // Non-blocking accept so the thread can notice the stop flag between
        // connections. A blocking `accept` cannot be interrupted from another
        // thread, which is why the earlier join hung.
        listener.set_nonblocking(true).expect("set non-blocking");
        let server = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                loop {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut buf = Vec::new();
                            let mut chunk = [0u8; 512];
                            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                match stream.read(&mut chunk) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                                }
                            }
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                honest_body.len()
                            );
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.write_all(honest_body);
                            let _ = stream.flush();
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                        Err(_) => break,
                    }
                }
            })
        };

        let url = format!("http://{addr}/page");
        let honest_raw = b"<p>the true page</p>";
        let lie_raw = b"<p>a censored version</p>";

        // Two crawlers: an honest one (0x11) and a liar (0x44), each its own
        // network identity. The server is node b (0x22).
        let crawler = Ed25519Signer::from_seed(&[0x11u8; 32]);
        let liar = Ed25519Signer::from_seed(&[0x44u8; 32]);

        // The responder is created inside the runtime and handed back through
        // this slot so the assertions (which need a blocking re-fetch) run
        // outside it.
        let responder_slot: Arc<std::sync::Mutex<Option<Arc<DaemonResponder>>>> =
            Arc::new(std::sync::Mutex::new(None));

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            // Node b: the server with a DaemonResponder.
            let net_b = Libp2pNetwork::new(Libp2pConfig {
                network_id: GenesisSpec::local("crawl-net").network_id,
                identity_seed: [0x22u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net b");
            let responder = Arc::new(DaemonResponder::new(net_b.node_id()));
            net_b
                .set_responder(responder.clone())
                .await
                .expect("install responder on b");
            *responder_slot.lock().expect("slot") = Some(responder.clone());

            let b_addr = {
                let mut bound = None;
                for _ in 0..200 {
                    if let Some(a) = net_b.listen_addresses().first().cloned() {
                        bound = Some(a);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                bound.expect("b listens")
            };

            // Node a: the honest crawler. Node c: the liar.
            let net_a = Libp2pNetwork::new(Libp2pConfig {
                network_id: GenesisSpec::local("crawl-net").network_id,
                identity_seed: [0x11u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net a");
            let net_c = Libp2pNetwork::new(Libp2pConfig {
                network_id: GenesisSpec::local("crawl-net").network_id,
                identity_seed: [0x44u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net c");

            for (net, who) in [(&net_a, "the honest crawler"), (&net_c, "the liar")] {
                net.bootstrap(&b_addr).await.expect("bootstrap");
                let mut connected = false;
                for _ in 0..200 {
                    if net.peers().contains(&net_b.node_id()) {
                        connected = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                assert!(connected, "{who} never reached the server");
            }

            // The honest crawler sends the true page; the server admits it.
            let honest_doc = sign_doc(honest_raw, &url, 100, Vec::new(), &crawler);
            let honest_payload = serde_json::to_vec(&honest_doc).expect("serialize honest");
            net_a
                .request(net_b.node_id(), &honest_payload)
                .await
                .expect("send honest doc over QUIC");
            assert_eq!(
                responder.index_len(),
                1,
                "the server admits the honest doc over the wire"
            );

            // The liar sends a different page for the same URL. The server
            // admits it too, so two different crawlers disagree on one URL.
            let lie_doc = sign_doc(lie_raw, &url, 101, Vec::new(), &liar);
            let lie_payload = serde_json::to_vec(&lie_doc).expect("serialize lie");
            net_c
                .request(net_b.node_id(), &lie_payload)
                .await
                .expect("send lie doc over QUIC");
            assert_eq!(
                responder.index_len(),
                2,
                "the server admits the lie too, creating a disagreement"
            );
            // Drop the networks so their QUIC connections close before the
            // test returns: a lingering connection holding a runtime handle
            // would hang the test, not leak.
            drop(net_a);
            drop(net_c);
            drop(net_b);
        });
        let responder = responder_slot
            .lock()
            .expect("slot")
            .take()
            .expect("responder set");
        let proven = responder.resolve_pending(200, 60);
        assert_eq!(proven, 1, "the live re-fetch proves the lie faulty");
        assert_eq!(
            responder.faulty_crawlers(),
            vec![<Ed25519Signer as Signer>::node_id(&liar)],
            "the liar crawler is recorded faulty for the epoch slash"
        );

        // Stop the server thread: the accept loop is non-blocking, so the stop
        // flag is enough to end it. Join before asserting so the thread cannot
        // outlive the test.
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        server.join().expect("the HTTP server thread exits");
    }

    /// Live QUIC query and challenge halves: a requester (a) sends a signed
    /// `CrawledDoc`, a `Query`, and a `Challenge` to a serving node (b) over
    /// real QUIC. b admits the doc, answers the query with proof-carrying hits,
    /// and answers the challenge with openings; a verifies the inclusion proofs
    /// and the storage challenge client-side. This closes the last ack-only wire
    /// gap: a peer can ask a question and check the answer.
    #[cfg(feature = "libp2p")]
    #[test]
    fn live_query_and_challenge_are_answered_and_verified() {
        use std::sync::Arc;
        use std::time::Duration;

        use crate::serving::DaemonResponder;
        use argus_core::crypto::Hash;
        use argus_core::ids::ShardId;
        use argus_core::merkle::{MerkleTree, verify_inclusion};
        use argus_core::wire::{Challenge, Query};
        use argus_net::{Ed25519Signer, Libp2pConfig, Libp2pNetwork, PeerNetwork};
        use argus_query::posting_leaf;
        use argus_storage::proofs::verify_storage_challenge;

        // The requester's key doubles as its network identity and the signer of
        // the doc it sends, so the verified sender key matches the doc.
        let requester = Ed25519Signer::from_seed(&[0x55u8; 32]);
        let _server_signer = Ed25519Signer::from_seed(&[0x66u8; 32]);

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            // Node b: the server with a DaemonResponder that holds a shard.
            let net_b = Libp2pNetwork::new(Libp2pConfig {
                network_id: GenesisSpec::local("qnet").network_id,
                identity_seed: [0x66u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net b");
            let responder = Arc::new(DaemonResponder::new(net_b.node_id()));

            // Hold a shard with known leaves so a challenge has openings.
            let shard = ShardId(3);
            let leaves: Vec<Hash> = (0u32..64).map(|i| Hash::of(&i.to_le_bytes())).collect();
            responder.hold_shard(shard, leaves.clone());
            // The requester is given the shard root to verify against.
            let shard_root = MerkleTree::new(leaves.clone()).root();

            net_b
                .set_responder(responder.clone())
                .await
                .expect("install responder on b");
            let b_addr = {
                let mut bound = None;
                for _ in 0..200 {
                    if let Some(a) = net_b.listen_addresses().first().cloned() {
                        bound = Some(a);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                bound.expect("b listens")
            };

            // Node a: the requester.
            let net_a = Libp2pNetwork::new(Libp2pConfig {
                network_id: GenesisSpec::local("qnet").network_id,
                identity_seed: [0x55u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net a");
            net_a.bootstrap(&b_addr).await.expect("bootstrap");
            let mut connected = false;
            for _ in 0..200 {
                if net_a.peers().contains(&net_b.node_id()) {
                    connected = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(connected, "the requester never reached the server");

            // The requester sends a signed CrawledDoc; b admits it. This is the
            // submit path over the wire, so the index has a real doc to query.
            let doc = argus_crawler::sign_doc(
                b"<p>the rust language is fast</p>",
                "https://example.com/rust",
                100,
                Vec::new(),
                &requester,
            );
            let doc_payload = serde_json::to_vec(&doc).expect("doc serializable");
            net_a
                .request(net_b.node_id(), &doc_payload)
                .await
                .expect("send doc over QUIC");
            assert_eq!(
                responder.index_len(),
                1,
                "the server admits the crawler's doc over the wire"
            );

            // The requester sends a Query; b answers with proof-carrying hits.
            let query = Query {
                terms: vec!["rust".to_owned()],
                limit: 10,
                snapshot: None,
                nonce: 7,
            };
            let query_payload = serde_json::to_vec(&query).expect("query serializable");
            let reply = net_a
                .request(net_b.node_id(), &query_payload)
                .await
                .expect("query over QUIC");
            assert!(!reply.is_empty(), "the server answered the query");
            let response: argus_core::wire::QueryResponse =
                serde_json::from_slice(&reply).expect("reply is a QueryResponse");
            assert_eq!(response.hits.len(), 1);
            let hit = &response.hits[0];
            assert_eq!(hit.doc_id, doc.doc_id);
            assert!(
                verify_inclusion(
                    response.postings_root,
                    posting_leaf(hit),
                    &response.proofs[0]
                ),
                "the hit carries a valid inclusion proof"
            );

            // The requester sends a Challenge for a held shard; b answers with
            // openings; a verifies them against the shard root it was given.
            let challenge = Challenge {
                shard,
                leaves: vec![0, 5, 63],
                epoch: argus_core::time::Epoch(4),
                nonce: 42,
            };
            let challenge_payload = serde_json::to_vec(&challenge).expect("challenge serializable");
            let reply = net_a
                .request(net_b.node_id(), &challenge_payload)
                .await
                .expect("challenge over QUIC");
            assert!(!reply.is_empty(), "the server answered the challenge");
            let response: argus_core::wire::ChallengeResponse =
                serde_json::from_slice(&reply).expect("reply is a ChallengeResponse");
            assert_eq!(response.shard, shard);
            assert_eq!(response.nonce, challenge.nonce);
            assert_eq!(response.openings.len(), challenge.leaves.len());
            assert!(
                verify_storage_challenge(&challenge, &response, shard_root).is_ok(),
                "the openings verify against the shard root"
            );
        });
    }

    /// Live PoSt slash: a validator (a) and two real hosters (b good, c bad)
    /// over QUIC. a holds commitments for one shard: b holds the correct tree
    /// and c holds a different one. a runs its validator loop against the real
    /// network; b's openings prove and b is credited, while c's openings fail
    /// the commitment root and c is slashed. This proves the PoSt fault ->
    /// slash path end to end with real processes and real QUIC.
    #[cfg(feature = "libp2p")]
    #[test]
    fn live_poist_sweep_proves_one_hoster_and_slashes_the_other() {
        use std::sync::Arc;
        use std::time::Duration;

        use argus_core::config::BootstrapPhase;
        use argus_core::ids::NodeId;
        use argus_core::merkle::MerkleTree;
        use argus_core::wire::Challenge;
        use argus_econ::{Obol, meter::Rates};
        use argus_net::{Libp2pConfig, Libp2pNetwork, PeerNetwork, WireRequest, WireResponder};
        use argus_storage::ShardCommitment;
        use argus_storage::proofs::answer_storage_challenge;

        use crate::validator::ValidatorLoop;

        // A hoster responder: holds one shard tree and answers challenges with
        // openings from it (or empty openings when configured to fail).
        #[derive(Clone)]
        struct HosterResponder {
            tree: Arc<MerkleTree>,
            fail: bool,
        }
        impl WireResponder for HosterResponder {
            fn respond(&self, request: &WireRequest<'_>) -> Vec<u8> {
                let Ok(challenge) = serde_json::from_slice::<Challenge>(request.payload) else {
                    return Vec::new();
                };
                let mut response = answer_storage_challenge(&self.tree, &challenge);
                if self.fail {
                    response.openings.clear();
                }
                serde_json::to_vec(&response).unwrap_or_default()
            }
        }

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let shard = argus_core::ids::ShardId(0);
            let leaves: Vec<argus_core::crypto::Hash> = (0u32..64)
                .map(|i| argus_core::crypto::Hash::of(&i.to_le_bytes()))
                .collect();
            let good_tree = MerkleTree::new(leaves.clone());
            // The bad hoster holds a DIFFERENT tree for the same shard, so its
            // openings do not match the commitment root the validator holds.
            let bad_leaves: Vec<argus_core::crypto::Hash> = (0u32..64)
                .map(|i| argus_core::crypto::Hash::of(&i.wrapping_add(1).to_le_bytes()))
                .collect();
            let bad_tree = MerkleTree::new(bad_leaves);

            // The good and bad hosters over QUIC.
            let net_b = Libp2pNetwork::new(Libp2pConfig {
                network_id: argus_net::genesis::GenesisSpec::local("poist-net").network_id,
                identity_seed: [0x66u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net b");
            let net_c = Libp2pNetwork::new(Libp2pConfig {
                network_id: argus_net::genesis::GenesisSpec::local("poist-net").network_id,
                identity_seed: [0x77u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net c");

            net_b
                .set_responder(Arc::new(HosterResponder {
                    tree: Arc::new(good_tree.clone()),
                    fail: false,
                }))
                .await
                .expect("b responder");
            net_c
                .set_responder(Arc::new(HosterResponder {
                    tree: Arc::new(bad_tree),
                    fail: false,
                }))
                .await
                .expect("c responder");

            // The validator (a) dials both hosters.
            let net_a = Libp2pNetwork::new(Libp2pConfig {
                network_id: argus_net::genesis::GenesisSpec::local("poist-net").network_id,
                identity_seed: [0x55u8; 32],
                listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
                max_peers_per_subnet: 8,
            })
            .await
            .expect("net a");
            for addr in net_b
                .listen_addresses()
                .iter()
                .chain(net_c.listen_addresses().iter())
            {
                net_a.bootstrap(addr).await.expect("bootstrap hoster");
            }
            for _ in 0..200 {
                if net_a.peers().len() >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(
                net_a.peers().len() >= 2,
                "the validator never reached both hosters"
            );

            let good_id = net_b.node_id();
            let bad_id = net_c.node_id();

            // Commitments for the shard, both to the SAME root (the good tree).
            // The bad hoster holds a different tree, so it cannot answer the
            // root the validator holds -> it faults and gets slashed.
            let commitment = |hoster: NodeId| ShardCommitment {
                hoster,
                shard,
                root: good_tree.root(),
                leaves: good_tree.len() as u64,
                bytes: 4096,
            };
            let mut economy = argus_consensus::EpochLoop::new(
                argus_core::time::Epoch::GENESIS,
                BootstrapPhase::Genesis,
                Rates::v1(),
            );
            economy.stake(good_id, Obol::from_obol(10)).unwrap();
            economy.stake(bad_id, Obol::from_obol(10)).unwrap();
            let mut loop_ =
                ValidatorLoop::new(economy, vec![commitment(good_id), commitment(bad_id)]);

            let settlement = loop_
                .tick(
                    &net_a,
                    loop_
                        .seed_source()
                        .seed_for(argus_core::time::Epoch::GENESIS),
                )
                .await
                .expect("the live sweep settles");

            // The good hoster is credited; the bad one is slashed.
            assert_eq!(
                settlement.credit(&good_id),
                Obol(4096),
                "the good hoster is paid for the proven PoSt"
            );
            assert_eq!(
                settlement.slashed(&bad_id),
                Obol::from_obol(10),
                "the bad hoster loses its stake to the slash"
            );
        });
    }
}
