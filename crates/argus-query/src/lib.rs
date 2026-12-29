//! # argus-query
//!
//! Turns a user/agent query into a trustworthy ranked result list.
//!
//! The pipeline, in order:
//! 1. **Normalize** the query terms (identical to the crawler — one term space).
//! 2. **Compute the scatter set** — which shards own those terms ([`argus_index::ShardMap`]).
//! 3. **Select a committee** of hosters for those shards ([`argus_reputation`]).
//! 4. **Fan out** the [`argus_core::wire::Query`] and collect [`QueryResponse`]s.
//! 5. **Verify** each response: inclusion proofs against the committed snapshot,
//!    and (optionally) retrieve-and-hash-check the top documents.
//! 6. **Re-rank** client-side: never trust a hoster's score. Combine verified
//!    BM25 with link-graph trust and the page's [`site`] optimization score in
//!    [`rank`].
//!
//! Steps 4–6 are the anti-manipulation core: a hoster can withhold documents,
//! but it cannot *add* or *fake* them without failing proof verification.
//!
//! [`light`] packages steps 5–6 for a **verify-only** consumer (a phone, or any
//! app that talks to a portal): given a committed result set, check every hit
//! and re-rank on the client, with no storage and no hosting.
//!
//! [`QueryResponse`]: argus_core::wire::QueryResponse

pub mod light;
pub mod rank;
pub mod scatter;
pub mod site;
pub mod trust;

pub use light::{LightHit, LightOutcome, result_leaf, results_root, verify_and_rank};
pub use rank::{RankConfig, bm25, combined_score};
pub use scatter::{QueryConfig, QueryOutcome, QueryRunner};
pub use site::{
    Component, OptimizationConfig, QualityScore, SiteBook, SiteProfile, SiteSignals,
    effective_quality, score as score_optimization,
};
pub use trust::{TrustConfig, TrustGraph, TrustScores, damp_by_stake_and_reputation};

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, NodeId, ShardId};
use argus_core::merkle::verify_inclusion;
use argus_core::wire::{Hit, Query, QueryResponse};
use argus_core::{ArgusError, Result};

/// Gather-pass accumulation: `doc → (content, score-bits) → (score, reporters)`.
///
/// Keying variants by the raw `f32` score bits groups only hosters that agree on
/// the *exact* score — the corroboration signal — while the `BTreeMap` ordering
/// keeps tie-breaks deterministic.
type CorroborationIndex = BTreeMap<DocId, BTreeMap<(Hash, u32), (f32, Vec<NodeId>)>>;

/// Canonical Merkle leaf for a query [`Hit`].
///
/// A hoster commits its postings list as a Merkle tree; each posting hashes to a
/// leaf binding the document, its term, its score, and its content hash. Clients
/// rebuild this leaf and check it against the response's `postings_root`, so a
/// hit cannot be altered — not its identity, not its score — without the proof
/// failing. That is what makes "hoster scores are untrusted" enforceable: a
/// fabricated or tampered hit is simply not provable.
#[must_use]
pub fn posting_leaf(hit: &Hit) -> Hash {
    Hash::combine(&[
        Hash::of(hit.doc_id.0.as_bytes()),
        Hash::of(&hit.term.0.to_le_bytes()),
        hit.content_hash,
        Hash::of(&hit.score.to_le_bytes()),
    ])
}

/// A hoster response that was dropped, with the reason.
///
/// A dropped response whose proof failed is evidence of a **provable fault** —
/// slashable against the responder in a full node (see `docs/consensus.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The hoster that returned the unusable response.
    pub responder: NodeId,
    /// Why the response was dropped.
    pub reason: String,
}

/// A document corroborated by independent hosters, before client-side ranking.
#[derive(Clone, Debug)]
pub struct CorroboratedDoc {
    /// Document id.
    pub doc_id: DocId,
    /// The score the plurality of hosters agreed on.
    pub consensus_score: f32,
    /// Content hash, for a follow-up retrieval + hash check.
    pub content_hash: Hash,
    /// Every hoster that reported this `(doc, score, content)` tuple.
    pub reported_by: Vec<NodeId>,
}

/// Output of a gather pass: corroborated documents plus the faults observed.
#[derive(Clone, Debug, Default)]
pub struct Aggregation {
    /// Verified, corroborated documents.
    pub docs: Vec<CorroboratedDoc>,
    /// Dropped responses, each a candidate provable fault.
    pub faults: Vec<Fault>,
}

/// A verified, ranked result handed back to the consumer.
#[derive(Clone, Debug)]
pub struct ScoredDoc {
    /// Document id.
    pub doc_id: DocId,
    /// Final client-side score.
    pub score: f32,
    /// Content hash, for a follow-up retrieval+verify.
    pub content_hash: Hash,
    /// Which hosters reported this document (for provenance/trust display).
    pub reported_by: Vec<NodeId>,
}

/// Reduces a set of raw [`QueryResponse`]s into a verified candidate set.
///
/// This is where cross-verification happens: proofs are checked against each
/// response's committed `postings_root`, and documents reported by more
/// independent hosters are more trustworthy. Responses that fail a check are
/// dropped (never fatal), so one bad hoster cannot break a query.
pub struct ResponseAggregator {
    /// Minimum number of hosters that must agree a posting exists. `1` in
    /// genesis phase (few peers), rising as the network matures.
    pub min_agreement: usize,
}

impl Default for ResponseAggregator {
    fn default() -> Self {
        Self { min_agreement: 1 }
    }
}

impl ResponseAggregator {
    /// Verify every response's proofs, then corroborate hits across hosters.
    ///
    /// A response pinned to an unexpected snapshot, or one whose proofs fail, is
    /// moved into [`Aggregation::faults`] rather than failing the query. A
    /// surviving hit is grouped by `(doc, score, content)`; because honest
    /// hosters compute BM25 deterministically they all produce the *same* tuple,
    /// so the tuple the most independent hosters agree on wins. A hoster lying
    /// about a score is therefore outvoted, and any tuple with fewer than
    /// `min_agreement` reporters is discarded.
    ///
    /// # Errors
    /// Reserved for structural failures; individual bad responses are collected
    /// as faults instead.
    pub fn aggregate(
        &self,
        snapshot: Option<Hash>,
        responses: &[QueryResponse],
    ) -> Result<Aggregation> {
        let mut faults = Vec::new();
        let mut by_doc: CorroborationIndex = BTreeMap::new();

        for response in responses {
            if snapshot.is_some_and(|expected| response.snapshot != expected) {
                faults.push(Fault {
                    responder: response.responder,
                    reason: "snapshot mismatch".into(),
                });
                continue;
            }
            if let Err(err) = self.verify_response(response) {
                faults.push(Fault {
                    responder: response.responder,
                    reason: err.to_string(),
                });
                continue;
            }
            for hit in &response.hits {
                let entry = by_doc
                    .entry(hit.doc_id)
                    .or_default()
                    .entry((hit.content_hash, hit.score.to_bits()))
                    .or_insert((hit.score, Vec::new()));
                entry.1.push(response.responder);
            }
        }

        let mut docs = Vec::new();
        for (doc_id, variants) in by_doc {
            // BTreeMap iteration is ordered, so ties break deterministically.
            let Some(((content_hash, _), (score, mut reporters))) = variants
                .into_iter()
                .max_by_key(|(_, (_, reporters))| reporters.len())
            else {
                continue;
            };
            reporters.sort_unstable();
            reporters.dedup();
            if reporters.len() < self.min_agreement {
                continue;
            }
            docs.push(CorroboratedDoc {
                doc_id,
                consensus_score: score,
                content_hash,
                reported_by: reporters,
            });
        }

        Ok(Aggregation { docs, faults })
    }

    /// Validate a single response's inclusion proofs.
    ///
    /// # Errors
    /// [`ArgusError::InvalidProof`] if the proofs array does not match the hits,
    /// or if any hit's leaf does not verify against `postings_root`.
    pub fn verify_response(&self, response: &QueryResponse) -> Result<()> {
        if response.proofs.len() != response.hits.len() {
            return Err(ArgusError::InvalidProof {
                subject: format!("hits/proofs length mismatch ({})", response.responder),
            });
        }
        for (hit, proof) in response.hits.iter().zip(&response.proofs) {
            if !verify_inclusion(response.postings_root, posting_leaf(hit), proof) {
                return Err(ArgusError::InvalidProof {
                    subject: format!("posting {} from {}", hit.doc_id, response.responder),
                });
            }
        }
        Ok(())
    }
}

/// The set of shards a query must touch.
#[must_use]
pub fn scatter_set(query: &Query, shard_map: &argus_index::ShardMap) -> Vec<ShardId> {
    shard_map.shards_for(&query.terms)
}
