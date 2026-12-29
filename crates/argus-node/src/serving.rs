//! The daemon's per-request wire handlers (the serving half of the wire).
//!
//! The transport hands every inbound application request to the installed
//! [`WireResponder`] ([`argus_net::WireResponder`]). This module installs one
//! for the daemon: it decodes the request payload and answers it.
//!
//! A request is only answered once the requester's handshake has completed
//! (the request carries the peer's verified public key, the
//! [`WireRequest::peer_key`]).
//!
//! This slice implements two handlers:
//!
//! - The `CrawledDoc` handler: a peer's signed document is verified with the
//!   peer's recovered public key and, if it checks out, admitted into the
//!   daemon's index (dedup by content hash). `Indexed` and `Duplicate` get
//!   the doc echoed back; a `BadSignature`, an undecodable payload, or a
//!   request without a peer key gets an empty frame.
//! - The `Query` handler: an inbound `Query` is answered from the daemon's
//!   index with proof-carrying hits — one hit per (doc, term) match, each
//!   hit carrying a Merkle inclusion proof against the response's
//!   `postings_root`. The hit score is the posting's term frequency for
//!   now (the client re-ranks); the receipt is a stand-in (unsigned, zero
//!   units) until the metering work lands.

use std::collections::HashSet;
use std::sync::Mutex;

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, NodeId, TermHash};
use argus_core::merkle::MerkleTree;
use argus_core::time::Epoch;
use argus_core::wire::{CrawledDoc, Hit, Query, QueryResponse, Receipt};
use argus_crawler::{Admission, Indexer};
use argus_net::{WireRequest, WireResponder};
use argus_query::posting_leaf;

/// The daemon's request responder: decodes inbound payloads and answers them.
pub struct DaemonResponder {
    index: Mutex<Indexer>,
    responder: NodeId,
}

impl DaemonResponder {
    /// Create a responder that answers wire requests as `responder`.
    #[must_use]
    pub fn new(responder: NodeId) -> Self {
        Self {
            index: Mutex::new(Indexer::new()),
            responder,
        }
    }

    /// Number of documents the daemon's index holds.
    #[cfg(test)]
    #[must_use]
    pub fn index_len(&self) -> usize {
        self.index.lock().expect("index lock").len()
    }

    /// The Merkle root over the daemon's index.
    #[must_use]
    pub fn index_root(&self) -> Hash {
        match self.index.lock() {
            Ok(index) => index.root(),
            Err(_) => Hash::of(b""),
        }
    }

    /// Collect the hits a query maps to: one hit per (doc, term) match,
    /// in query-term order, deduplicated by doc, capped at `limit`.
    fn query_hits(&self, query: &Query) -> Vec<Hit> {
        let mut hits = Vec::new();
        if query.limit == 0 {
            return hits;
        }
        let mut seen: HashSet<DocId> = HashSet::new();
        let Ok(index) = self.index.lock() else {
            return hits;
        };
        for term in &query.terms {
            for posting in index.postings(term) {
                if hits.len() >= query.limit {
                    break;
                }
                if !seen.insert(posting.doc_id) {
                    continue;
                }
                if let Some(doc) = index.document(&posting.doc_id) {
                    // The score is the posting's term frequency; the
                    // client re-ranks.
                    hits.push(Hit {
                        doc_id: posting.doc_id,
                        term: TermHash::of(term),
                        score: posting.tf as f32,
                        content_hash: doc.content_hash,
                    });
                }
            }
        }
        hits
    }

    /// Answer a decoded `Query` with a proof-carrying [`QueryResponse`].
    fn answer_query(&self, request: &WireRequest<'_>, query: &Query) -> Vec<u8> {
        let hits = self.query_hits(query);
        let leaves: Vec<Hash> = hits.iter().map(posting_leaf).collect();
        let tree = MerkleTree::new(leaves);
        let postings_root = tree.root();
        let proofs = (0..hits.len())
            .map(|i| tree.proof(i).expect("every hit has an inclusion proof"))
            .collect();
        let snapshot = query.snapshot.unwrap_or_else(|| self.index_root());
        let receipt = Receipt {
            responder: self.responder,
            requester: request.peer,
            nonce: query.nonce,
            epoch: Epoch::GENESIS,
            units: 0,
            signature: Vec::new(),
        };
        let response = QueryResponse {
            responder: self.responder,
            hits,
            postings_root,
            proofs,
            snapshot,
            receipt,
        };
        serde_json::to_vec(&response).unwrap_or_default()
    }

    /// Admit a signed [`CrawledDoc`] offered by the requester.
    fn answer_crawled_doc(&self, request: &WireRequest<'_>, doc: &CrawledDoc) -> Vec<u8> {
        // A document is only admitted if the request carries the peer's
        // verified public key; without it the signature cannot be checked.
        let Some(verifier) = request.peer_key else {
            return Vec::new();
        };
        let Ok(mut index) = self.index.lock() else {
            return Vec::new();
        };
        match index.admit(doc, &verifier) {
            Admission::Indexed | Admission::Duplicate => {
                serde_json::to_vec(doc).unwrap_or_default()
            }
            Admission::BadSignature => Vec::new(),
        }
    }
}

impl WireResponder for DaemonResponder {
    fn respond(&self, request: &WireRequest<'_>) -> Vec<u8> {
        // A request is only answered once the requester's handshake has
        // completed: the request must carry the peer's verified public key.
        if request.peer_key.is_none() {
            return Vec::new();
        }
        // The signed `CrawledDoc` handler.
        if let Ok(doc) = serde_json::from_slice::<CrawledDoc>(request.payload) {
            return self.answer_crawled_doc(request, &doc);
        }
        // The `Query` handler.
        if let Ok(query) = serde_json::from_slice::<Query>(request.payload) {
            return self.answer_query(request, &query);
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::merkle::verify_inclusion;
    use argus_crawler::sign_doc;
    use argus_net::{Ed25519Signer, Ed25519Verifier, WireRequest};

    fn daemon_node() -> NodeId {
        NodeId(Hash([9; 32]))
    }

    fn key(seed: u8) -> Ed25519Signer {
        Ed25519Signer::from_seed(&[seed; 32])
    }

    fn make_doc_with(raw: &[u8]) -> (CrawledDoc, Ed25519Signer) {
        let crawler = key(9);
        let doc = sign_doc(raw, "https://example.com/a", 1, Vec::new(), &crawler);
        (doc, crawler)
    }

    fn make_doc() -> (CrawledDoc, Ed25519Signer) {
        make_doc_with(b"hello argus")
    }

    fn payload_of(doc: &CrawledDoc) -> Vec<u8> {
        serde_json::to_vec(doc).expect("doc is serializable")
    }

    fn request_for<'a>(
        doc: &'a CrawledDoc,
        peer_key: Option<Ed25519Verifier>,
        payload: &'a [u8],
    ) -> WireRequest<'a> {
        WireRequest {
            peer: doc.crawler,
            peer_key,
            payload,
        }
    }

    #[test]
    fn a_signed_crawled_doc_is_admitted_and_echoed() {
        let (doc, crawler) = make_doc();
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        let reply = responder.respond(&request);
        let echoed: CrawledDoc = serde_json::from_slice(&reply).expect("reply is the admitted doc");
        assert_eq!(echoed.doc_id, doc.doc_id);
        assert_eq!(responder.index_len(), 1);
    }

    #[test]
    fn a_duplicate_doc_is_admitted_once() {
        let (doc, crawler) = make_doc();
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(!responder.respond(&request).is_empty());
        assert!(!responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 1);
    }

    #[test]
    fn a_tampered_signature_is_refused() {
        let (mut doc, crawler) = make_doc();
        doc.signature[0] ^= 0xff;
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 0);
    }

    #[test]
    fn a_doc_signed_by_another_key_is_refused() {
        let (doc, _crawler) = make_doc();
        // The request claims a different (verifier's) identity.
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(key(1).verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 0);
    }

    #[test]
    fn a_request_without_a_peer_key_is_refused() {
        let (doc, _crawler) = make_doc();
        let payload = payload_of(&doc);
        let request = request_for(&doc, None, &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 0);
    }

    #[test]
    fn a_payload_that_is_neither_crawled_doc_nor_query_is_not_answered() {
        let (doc, crawler) = make_doc();
        let payload = b"not a message".to_vec();
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(responder.respond(&request).is_empty());
    }

    #[test]
    fn a_query_is_answered_with_proof_carrying_hits() {
        let (doc, crawler) = make_doc_with(b"The Rust language is fast");
        // Admit the doc through the responder first.
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(!responder.respond(&request).is_empty());

        let query = Query {
            terms: vec!["rust".to_owned()],
            limit: 10,
            snapshot: None,
            nonce: 5,
        };
        let payload = serde_json::to_vec(&query).expect("query is serializable");
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let reply = responder.respond(&request);
        assert!(!reply.is_empty());
        let response: QueryResponse =
            serde_json::from_slice(&reply).expect("reply is a QueryResponse");
        assert_eq!(response.hits.len(), 1);
        let hit = &response.hits[0];
        assert_eq!(hit.doc_id, doc.doc_id);
        assert_eq!(hit.term, TermHash::of("rust"));
        assert_eq!(response.proofs.len(), 1);
        assert!(verify_inclusion(
            response.postings_root,
            posting_leaf(hit),
            &response.proofs[0]
        ));
        // Without a pinned snapshot the answer is pinned to the index root.
        assert_eq!(response.snapshot, responder.index_root());
    }

    #[test]
    fn a_query_with_unknown_terms_returns_no_hits() {
        let (doc, crawler) = make_doc_with(b"The Rust language is fast");
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let responder = DaemonResponder::new(daemon_node());
        assert!(!responder.respond(&request).is_empty());

        let query = Query {
            terms: vec!["nothingmatches".to_owned()],
            limit: 10,
            snapshot: None,
            nonce: 1,
        };
        let payload = serde_json::to_vec(&query).expect("query is serializable");
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let reply = responder.respond(&request);
        assert!(!reply.is_empty());
        let response: QueryResponse =
            serde_json::from_slice(&reply).expect("reply is a QueryResponse");
        assert!(response.hits.is_empty());
        assert!(response.proofs.is_empty());
        assert_eq!(response.snapshot, responder.index_root());
    }
}
