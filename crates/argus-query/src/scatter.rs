//! The async scatter-gather loop over a [`PeerNetwork`].
//!
//! This is the query lifecycle end to end, minus the transport itself:
//!
//! ```text
//!   terms ──normalize──▶ Query ──ShardMap──▶ shards
//!                                            │
//!                       PeerDirectory ──────┤ providers
//!                       select_committee ───┤ committee (per shard)
//!                                            ▼
//!              PeerNetwork::request × committee × shards  (with timeouts)
//!                                            │
//!                       ResponseAggregator ◀─┘  verify proofs + corroborate
//!                                            │
//!                       rank (client-side) ──▶ ranked, provenance-tagged hits
//! ```
//!
//! Two invariants make the result trustworthy without trusting any single peer:
//! every response is proof-checked before a hit is kept, and the final order is
//! recomputed on the client from corroborated evidence — so a colluding hoster
//! can withhold or invent *nothing* that survives verification.

use std::collections::BTreeSet;
use std::time::Duration;

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::wire::{Query, QueryResponse};
use argus_core::{ArgusError, Result};
use argus_index::ShardMap;
use argus_net::{PeerDirectory, PeerNetwork};
use argus_reputation::{Candidate, select_committee};

use crate::rank::{RankConfig, combined_score};
use crate::{CorroboratedDoc, Fault, ResponseAggregator, ScoredDoc, scatter_set};

/// Knobs for a scatter-gather query.
#[derive(Clone, Debug)]
pub struct QueryConfig {
    /// Ranking weights and BM25 parameters.
    pub rank: RankConfig,
    /// Minimum independent hosters that must corroborate a document.
    pub min_agreement: usize,
    /// Hosters to ask per shard.
    pub committee_size: usize,
    /// Per-request timeout; a silent hoster is a fault, not a stall.
    pub timeout: Duration,
    /// Snapshot to pin answers to (`None` accepts the responder's latest).
    pub snapshot: Option<Hash>,
}

impl Default for QueryConfig {
    fn default() -> Self {
        Self {
            rank: RankConfig::default(),
            min_agreement: 1,
            committee_size: argus_core::REPUTATION_COMMITTEE_SIZE,
            timeout: Duration::from_secs(2),
            snapshot: None,
        }
    }
}

/// The outcome of a network query.
#[derive(Clone, Debug, Default)]
pub struct QueryOutcome {
    /// Verified, re-ranked hits.
    pub hits: Vec<ScoredDoc>,
    /// Dropped responses (candidate provable faults).
    pub faults: Vec<Fault>,
    /// How many distinct hosters answered.
    pub responders: usize,
    /// How many shards the query touched.
    pub shards: usize,
}

/// Drives scatter-gather queries over a [`PeerNetwork`].
pub struct QueryRunner<'a, N: PeerNetwork> {
    network: &'a N,
    directory: &'a PeerDirectory,
    shard_map: ShardMap,
    candidates: &'a [Candidate],
    config: QueryConfig,
}

impl<'a, N: PeerNetwork> QueryRunner<'a, N> {
    /// Create a runner.
    #[must_use]
    pub fn new(
        network: &'a N,
        directory: &'a PeerDirectory,
        shard_map: ShardMap,
        candidates: &'a [Candidate],
        config: QueryConfig,
    ) -> Self {
        Self {
            network,
            directory,
            shard_map,
            candidates,
            config,
        }
    }

    /// Fan a query out to each shard's committee, verify the replies, and rank.
    ///
    /// Partial results are the norm: an unreachable, silent, or malformed
    /// responder becomes a fault and is skipped, never blocking the query.
    /// Returned hits are ordered by the client-side scorer, so the committee
    /// influences *which* documents are corroborated but never the final order.
    ///
    /// # Errors
    /// [`ArgusError::Codec`] if the query cannot be encoded for the wire.
    pub async fn run(&self, terms: &[String], limit: usize, nonce: u64) -> Result<QueryOutcome> {
        let query = Query {
            terms: terms.to_vec(),
            limit,
            snapshot: self.config.snapshot,
            nonce,
        };
        let payload =
            serde_json::to_vec(&query).map_err(|err| ArgusError::Codec(err.to_string()))?;
        let shards = scatter_set(&query, &self.shard_map);

        let mut responses = Vec::new();
        let mut faults = Vec::new();
        let mut responders = BTreeSet::new();

        for shard in &shards {
            for peer in self.committee_for(*shard, nonce) {
                let reply =
                    tokio::time::timeout(self.config.timeout, self.network.request(peer, &payload))
                        .await;
                match reply {
                    Ok(Ok(bytes)) => match serde_json::from_slice::<QueryResponse>(&bytes) {
                        Ok(response) => {
                            responders.insert(peer);
                            responses.push(response);
                        }
                        Err(err) => faults.push(Fault {
                            responder: peer,
                            reason: format!("codec: {err}"),
                        }),
                    },
                    Ok(Err(err)) => faults.push(Fault {
                        responder: peer,
                        reason: err.to_string(),
                    }),
                    Err(_elapsed) => faults.push(Fault {
                        responder: peer,
                        reason: "timeout".into(),
                    }),
                }
            }
        }

        let aggregator = ResponseAggregator {
            min_agreement: self.config.min_agreement,
        };
        let mut aggregation = aggregator.aggregate(self.config.snapshot, &responses)?;
        faults.append(&mut aggregation.faults);

        let hits = rank(&self.config.rank, aggregation.docs, limit);

        Ok(QueryOutcome {
            hits,
            faults,
            responders: responders.len(),
            shards: shards.len(),
        })
    }

    /// The hosters to ask for `shard`: its providers, narrowed to a
    /// stake-weighted committee seeded by the query nonce.
    fn committee_for(&self, shard: ShardId, nonce: u64) -> Vec<NodeId> {
        let pool: Vec<Candidate> = self
            .directory
            .providers(shard)
            .iter()
            .filter_map(|node| self.candidates.iter().find(|c| c.node == *node).copied())
            .collect();
        select_committee(
            &pool,
            self.config.committee_size,
            nonce ^ u64::from(shard.0),
        )
    }
}

/// Normalize corroborated scores to `[0, 1]`, blend the ranked axes, and order
/// deterministically (score desc, then doc id for a stable tie-break).
fn rank(config: &RankConfig, docs: Vec<CorroboratedDoc>, limit: usize) -> Vec<ScoredDoc> {
    let best = docs
        .iter()
        .map(|doc| doc.consensus_score)
        .fold(0.0_f32, f32::max);
    let mut hits: Vec<ScoredDoc> = docs
        .into_iter()
        .map(|doc| {
            let text = if best > 0.0 {
                (doc.consensus_score / best).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ScoredDoc {
                doc_id: doc.doc_id,
                // Trust and site-quality are not carried on the wire yet, so the
                // network path currently orders on text relevance alone.
                score: combined_score(config, text, 0.0, 0.0),
                content_hash: doc.content_hash,
                reported_by: doc.reported_by,
            }
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.doc_id.cmp(&b.doc_id))
    });
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::crypto::MerkleProof;
    use argus_core::ids::{DocId, TermHash};
    use argus_core::merkle::MerkleTree;
    use argus_core::time::Epoch;
    use argus_core::wire::{Hit, Receipt};
    use argus_net::MockNetwork;

    const SNAPSHOT: Hash = Hash([9u8; 32]);

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn hoster(node: NodeId, stake: u64) -> Candidate {
        Candidate {
            node,
            score: 0.8,
            stake,
        }
    }

    fn hit(doc_id: DocId, term: &str, score: f32, content: u8) -> Hit {
        Hit {
            doc_id,
            term: TermHash::of(term),
            score,
            content_hash: Hash([content; 32]),
        }
    }

    fn receipt(responder: NodeId) -> Receipt {
        Receipt {
            responder,
            requester: responder,
            nonce: 0,
            epoch: Epoch::GENESIS,
            units: 0,
            signature: Vec::new(),
        }
    }

    /// A response whose proofs genuinely verify for `hits`.
    fn proved(responder: NodeId, hits: Vec<Hit>) -> QueryResponse {
        let tree = MerkleTree::new(hits.iter().map(crate::posting_leaf).collect());
        let root = tree.root();
        let proofs = (0..hits.len())
            .map(|i| tree.proof(i).expect("leaf has a proof"))
            .collect();
        QueryResponse {
            responder,
            hits,
            postings_root: root,
            proofs,
            snapshot: SNAPSHOT,
            receipt: receipt(responder),
        }
    }

    /// A response whose proofs cannot verify (empty sibling path).
    fn forged(responder: NodeId, hits: Vec<Hit>) -> QueryResponse {
        QueryResponse {
            proofs: hits
                .iter()
                .map(|_| MerkleProof {
                    siblings: Vec::new(),
                    path: 0,
                })
                .collect(),
            postings_root: Hash([0u8; 32]),
            responder,
            hits,
            snapshot: SNAPSHOT,
            receipt: receipt(responder),
        }
    }

    fn terms() -> Vec<String> {
        vec!["rust".to_owned()]
    }

    #[tokio::test]
    async fn honest_hits_verify_and_rank() {
        let shard_map = ShardMap::new(16);
        let shard = shard_map.shard_of("rust");
        let a = DocId::new();
        let b = DocId::new();

        let net = MockNetwork::new();
        let mut dir = PeerDirectory::new();
        let mut cands = Vec::new();
        for i in 1u8..=3 {
            let peer = node(i);
            let resp = proved(peer, vec![hit(a, "rust", 2.0, 1), hit(b, "rust", 1.0, 2)]);
            net.add_peer(peer, serde_json::to_vec(&resp).unwrap());
            dir.announce(shard, peer);
            cands.push(hoster(peer, 100));
        }

        let cfg = QueryConfig {
            min_agreement: 2,
            committee_size: 3,
            ..QueryConfig::default()
        };
        let runner = QueryRunner::new(&net, &dir, shard_map, &cands, cfg);
        let outcome = runner.run(&terms(), 10, 1).await.unwrap();

        assert_eq!(outcome.shards, 1);
        assert_eq!(outcome.responders, 3);
        assert!(outcome.faults.is_empty(), "{:?}", outcome.faults);
        assert_eq!(outcome.hits.len(), 2);
        // A (score 2.0) outranks B (score 1.0), and both are corroborated thrice.
        assert_eq!(outcome.hits[0].doc_id, a);
        assert_eq!(outcome.hits[1].doc_id, b);
        assert_eq!(outcome.hits[0].reported_by.len(), 3);
    }

    #[tokio::test]
    async fn forged_hit_is_dropped_and_flagged() {
        let shard_map = ShardMap::new(16);
        let shard = shard_map.shard_of("rust");
        let real = DocId::new();
        let honest = node(1);
        let liar = node(2);

        let net = MockNetwork::new();
        let mut dir = PeerDirectory::new();
        let mut cands = Vec::new();

        // An honest hoster with a genuinely proven document.
        net.add_peer(
            honest,
            serde_json::to_vec(&proved(honest, vec![hit(real, "rust", 1.0, 1)])).unwrap(),
        );
        // A liar inventing a document whose proof cannot verify.
        net.add_peer(
            liar,
            serde_json::to_vec(&forged(liar, vec![hit(DocId::new(), "rust", 99.0, 7)])).unwrap(),
        );
        for peer in [honest, liar] {
            dir.announce(shard, peer);
            cands.push(hoster(peer, 100));
        }

        let cfg = QueryConfig {
            min_agreement: 1,
            committee_size: 2,
            ..QueryConfig::default()
        };
        let runner = QueryRunner::new(&net, &dir, shard_map, &cands, cfg);
        let outcome = runner.run(&terms(), 10, 1).await.unwrap();

        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].doc_id, real);
        assert_eq!(outcome.faults.len(), 1);
        assert_eq!(outcome.faults[0].responder, liar);
    }

    #[tokio::test]
    async fn score_liar_cannot_change_order() {
        let shard_map = ShardMap::new(16);
        let shard = shard_map.shard_of("rust");
        let a = DocId::new();
        let b = DocId::new();

        let net = MockNetwork::new();
        let mut dir = PeerDirectory::new();
        let mut cands = Vec::new();

        // Three honest hosters agree: A (2.0) beats B (1.0).
        for i in 1u8..=3 {
            let peer = node(i);
            let resp = proved(peer, vec![hit(a, "rust", 2.0, 1), hit(b, "rust", 1.0, 2)]);
            net.add_peer(peer, serde_json::to_vec(&resp).unwrap());
            dir.announce(shard, peer);
            cands.push(hoster(peer, 100));
        }
        // A fourth inflates B's score; its proof is valid, so this is a pure
        // relevance lie that the consensus must absorb.
        let liar = node(4);
        net.add_peer(
            liar,
            serde_json::to_vec(&proved(liar, vec![hit(b, "rust", 100.0, 2)])).unwrap(),
        );
        dir.announce(shard, liar);
        cands.push(hoster(liar, 100));

        let cfg = QueryConfig {
            min_agreement: 2,
            committee_size: 4,
            ..QueryConfig::default()
        };
        let runner = QueryRunner::new(&net, &dir, shard_map, &cands, cfg);
        let outcome = runner.run(&terms(), 10, 1).await.unwrap();

        assert_eq!(outcome.hits.len(), 2);
        assert_eq!(outcome.hits[0].doc_id, a, "A must still rank first");
        assert_eq!(outcome.hits[1].doc_id, b);
    }
}
