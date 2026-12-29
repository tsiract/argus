//! Wire vocabulary: the messages peers exchange.
//!
//! These are transport-agnostic data shapes. `argus-net` encodes them onto the
//! chosen transport (see the `libp2p` feature); `argus-query` and
//! `argus-storage` produce and consume them.

use serde::{Deserialize, Serialize};

use crate::crypto::{Hash, MerkleProof};
use crate::ids::{DocId, NodeId, ShardId, TermHash};
use crate::time::Epoch;

/// A search request fanned out to a committee of hosters.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Query {
    /// Normalized query terms (the requester normalizes, so hosters agree).
    pub terms: Vec<String>,
    /// Maximum hits requested per shard.
    pub limit: usize,
    /// Index snapshot the requester wants answers pinned to, if any.
    pub snapshot: Option<Hash>,
    /// Client nonce to correlate replies.
    pub nonce: u64,
}

/// A single scored document returned in answer to a [`Query`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hit {
    /// Document identity.
    pub doc_id: DocId,
    /// Which shard/term this hit belongs to.
    pub term: TermHash,
    /// Local BM25 score (untrusted; the client re-ranks).
    pub score: f32,
    /// Content hash of the stored document body (binds retrieval to content).
    pub content_hash: Hash,
}

/// A hoster's answer to a [`Query`], with the proof the client needs to trust it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryResponse {
    /// The peer that answered.
    pub responder: NodeId,
    /// Scored hits.
    pub hits: Vec<Hit>,
    /// Commitment to the postings list the hits came from.
    pub postings_root: Hash,
    /// Inclusion proof binding each hit to `postings_root`.
    pub proofs: Vec<MerkleProof>,
    /// Snapshot this response is pinned to.
    pub snapshot: Hash,
    /// Signed receipt used for metering (paid retrieval).
    pub receipt: Receipt,
}

/// A signed proof-of-service receipt: "I served this response at this epoch".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    /// Responder identity.
    pub responder: NodeId,
    /// Requester identity (who is being billed).
    pub requester: NodeId,
    /// Query nonce being served.
    pub nonce: u64,
    /// Epoch the service occurred in.
    pub epoch: Epoch,
    /// Metered units served (bytes-returned-weighted).
    pub units: u64,
    /// Detached signature over the above fields.
    pub signature: Vec<u8>,
}

/// A storage challenge obeyed by a hoster to prove it still holds data (PoSt).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Challenge {
    /// Shard being challenged.
    pub shard: ShardId,
    /// Random leaf offsets the hoster must open.
    pub leaves: Vec<u64>,
    /// Epoch of the challenge.
    pub epoch: Epoch,
    /// Verifier nonce.
    pub nonce: u64,
}

/// A hoster's answer to a [`Challenge`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChallengeResponse {
    /// Shard answered.
    pub shard: ShardId,
    /// Opened leaves and their proofs, positionally matching the challenge.
    pub openings: Vec<LeafOpening>,
    /// Nonce echoed back.
    pub nonce: u64,
    /// The shard root the openings are proven against, so a remote verifier
    /// can check them without a separate round trip.
    pub shard_root: Hash,
}

/// A validator's signed vote for one proposal.
///
/// The leader broadcasts the proposal (its `digest` and the epoch); each
/// validator replies with a vote that signs that digest under its own key. The
/// leader collects votes and finalizes the commit only when quorum of the
/// committee signs it, so two live validators co-sign each other's commits
/// without either holding the other's key. The vote is authenticated by the
/// transport (the sender's handshake key is in `WireRequest::peer_key`) and by
/// the signature over the digest, so a forged or replayed vote is rejected.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Vote {
    /// Epoch the vote is for.
    pub epoch: Epoch,
    /// Digest of the proposal being voted on.
    pub digest: Hash,
    /// The signer's signature over the digest bytes.
    pub signature: Vec<u8>,
}

/// The leader's reply to a vote: whether the round has quorum and the finalized
/// commit (empty when it does not yet, or if the vote was rejected).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoteAck {
    /// The proposal digest this ack is for (echoed so the sender can match it).
    pub digest: Hash,
    /// Whether the round now carries quorum.
    pub ready: bool,
    /// The finalized commit, present when `ready` and the leader finalized.
    pub commit: Option<SnapshotCommit>,
}

/// One opened leaf of a shard Merkle tree.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LeafOpening {
    /// Leaf index.
    pub index: u64,
    /// Leaf value hash.
    pub value: Hash,
    /// Merkle proof up to the shard root.
    pub proof: MerkleProof,
}

/// A crawler's submission of a newly discovered document for indexing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CrawledDoc {
    /// Assigned document id.
    pub doc_id: DocId,
    /// Canonical source URL (provenance).
    pub source_url: String,
    /// Content hash of the body.
    pub content_hash: Hash,
    /// When it was fetched (wall clock, informational only).
    pub fetched_at_unix: i64,
    /// Extracted normalized terms and their positions (the forward index).
    pub terms: Vec<(TermHash, Vec<u32>)>,
    /// Outbound links (for link-graph ranking), by target content hash.
    pub links: Vec<Hash>,
    /// Crawler identity.
    pub crawler: NodeId,
    /// Detached signature over the doc payload.
    pub signature: Vec<u8>,
}

/// A metered unit of work, the atom of payout.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Meter {
    /// Storage proven for `shard` this epoch.
    StorageProven {
        /// Shard proven.
        shard: ShardId,
        /// Epoch proven in.
        epoch: Epoch,
        /// Bytes under management.
        bytes: u64,
    },
    /// Retrieval served, referenced by its receipt.
    RetrievalServed(Receipt),
    /// Crawled document accepted (paid after a challenge window).
    CrawlAccepted {
        /// Accepted document.
        doc_id: DocId,
        /// Epoch accepted in.
        epoch: Epoch,
    },
}

/// An epoch commitment co-signed by the validator set each epoch.
///
/// Three roots bind the epoch's state (see `docs/consensus.md §2`):
/// - `index_root` — Merkle fold of every shard's postings root;
/// - `stake_root` — commitment to the stake table;
/// - `settlement_root` — commitment to the epoch's net payouts and slashes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotCommit {
    /// Epoch the commit covers.
    pub epoch: Epoch,
    /// Merkle fold of all index shard roots.
    pub index_root: Hash,
    /// Commitment to the stake table.
    pub stake_root: Hash,
    /// Commitment to net payouts and slashes.
    pub settlement_root: Hash,
    /// Validator signatures over the three roots and `epoch`.
    pub signatures: Vec<(NodeId, Vec<u8>)>,
}

impl SnapshotCommit {
    /// A canonical digest of the commit's binding fields — `epoch` plus the
    /// three roots — deliberately **excluding `signatures`**, which vary by
    /// signer ordering and are not part of the committed state.
    ///
    /// This is the identity of an epoch's state: two nodes that agree on the
    /// committed roots compute the same digest, and any change to a root yields
    /// a different one.
    #[must_use]
    pub fn digest(&self) -> Hash {
        let mut buf = Vec::with_capacity(8 + 3 * 32);
        buf.extend_from_slice(&self.epoch.0.to_le_bytes());
        buf.extend_from_slice(&self.index_root.0);
        buf.extend_from_slice(&self.stake_root.0);
        buf.extend_from_slice(&self.settlement_root.0);
        Hash::of(&buf)
    }

    /// The committee-selection seed an epoch derives from the **previous**
    /// epoch's commit (see [`select_committee`] in `argus-reputation`).
    ///
    /// The seed is a pure function of the previous commit's digest: it is
    /// **unpredictable before that epoch closes** (the roots are not known
    /// until settlement and the index fold) and **verifiable after** (everyone
    /// recomputes it from the public commit). This is what stops a hoster from
    /// grinding a favorable committee in advance — it cannot know the root it
    /// must hash against.
    ///
    /// [`select_committee`]: https://docs.rs/argus-reputation
    #[must_use]
    pub fn selection_seed(&self) -> u64 {
        let digest = self.digest();
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&digest.0[..8]);
        u64::from_le_bytes(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(epoch: u64, index: u8, stake: u8, settlement: u8) -> SnapshotCommit {
        SnapshotCommit {
            epoch: Epoch(epoch),
            index_root: Hash([index; 32]),
            stake_root: Hash([stake; 32]),
            settlement_root: Hash([settlement; 32]),
            signatures: Vec::new(),
        }
    }

    #[test]
    fn same_state_yields_the_same_seed_regardless_of_signatures() {
        let mut a = commit(7, 1, 2, 3);
        let b = commit(7, 1, 2, 3);
        a.signatures = vec![(NodeId(Hash([9; 32])), vec![1, 2, 3])];
        assert_eq!(a.digest(), b.digest());
        assert_eq!(a.selection_seed(), b.selection_seed());
    }

    #[test]
    fn any_root_change_changes_the_seed() {
        let base = commit(7, 1, 2, 3);
        assert_ne!(base.selection_seed(), commit(7, 9, 2, 3).selection_seed());
        assert_ne!(base.selection_seed(), commit(7, 1, 9, 3).selection_seed());
        assert_ne!(base.selection_seed(), commit(7, 1, 2, 9).selection_seed());
    }

    #[test]
    fn different_epochs_yield_different_seeds() {
        assert_ne!(
            commit(7, 1, 2, 3).selection_seed(),
            commit(8, 1, 2, 3).selection_seed()
        );
    }
}
