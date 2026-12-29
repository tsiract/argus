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
//! This slice implements three handlers:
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
//! - The `Challenge` handler: an inbound `Challenge` for a shard the daemon
//!   holds is answered with the challenged leaf values and their Merkle
//!   proofs (PoSt). A challenge for a shard the daemon does not hold gets an
//!   empty frame — silence the verifier records as a fault.

use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, NodeId, ShardId, TermHash};
use argus_core::merkle::MerkleTree;
use argus_core::time::Epoch;
use argus_core::wire::{Challenge, CrawledDoc, Hit, Query, QueryResponse, Receipt};
use argus_crawler::{Admission, Indexer, fetch_content_hash};
use argus_net::{WireRequest, WireResponder};
use argus_query::posting_leaf;
use argus_storage::proofs::answer_storage_challenge;

/// The daemon's request responder: decodes inbound payloads and answers them.
#[cfg_attr(not(test), allow(dead_code))]
pub struct DaemonResponder {
    index: Mutex<Indexer>,
    shards: Mutex<BTreeMap<ShardId, MerkleTree>>,
    responder: NodeId,
}

impl DaemonResponder {
    /// Create a responder that answers wire requests as `responder`.
    #[must_use]
    #[allow(dead_code)]
    pub fn new(responder: NodeId) -> Self {
        Self {
            index: Mutex::new(Indexer::new()),
            shards: Mutex::new(BTreeMap::new()),
            responder,
        }
    }

    /// Hold `shard` with the given Merkle `leaves`, so the daemon can prove
    /// storage for it when challenged.
    ///
    /// The boot path has no shard placement to load yet, so today only the
    /// tests call this; `TODO(host)` fills it when the hoster learns its shards.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn hold_shard(&self, shard: ShardId, leaves: Vec<Hash>) {
        if let Ok(mut shards) = self.shards.lock() {
            shards.insert(shard, MerkleTree::new(leaves));
        }
    }

    /// This responder's identity — the Argus id it answers as.
    #[must_use]
    #[allow(dead_code)]
    pub fn node_id(&self) -> NodeId {
        self.responder
    }

    /// The forward record for `doc_id`, if the index holds it.
    ///
    /// The HTTP query-role API uses it to give an agent the document's URL
    /// and title alongside the wire hit's content hash and score.
    #[must_use]
    #[allow(dead_code)]
    pub fn index_record(&self, doc_id: &DocId) -> Option<argus_index::DocRecord> {
        let index = self.index.lock().ok()?;
        index.document(doc_id).cloned()
    }

    /// Answer a wire `Query` payload, returning the serialized
    /// [`QueryResponse`].
    ///
    /// This runs the same answer logic the `WireResponder` uses, so the HTTP
    /// `/search` endpoint and a peer over the wire share one answer path (the
    /// HTTP layer then re-commits the returned hits with a light-client leaf).
    #[must_use]
    #[allow(dead_code)]
    pub fn answer_query_for(&self, payload: &[u8]) -> Vec<u8> {
        // One span per answered query, on the path the HTTP /search and the
        // wire Query both share, so a span tree is visible whether the answer
        // came over the API or a peer.
        let span = tracing::info_span!("answer_query");
        let _span = span.enter();
        let Ok(query) = serde_json::from_slice::<Query>(payload) else {
            return Vec::new();
        };
        let hits = self.query_hits(&query);
        tracing::debug!(hits = hits.len(), "answer_query hit");
        let leaves: Vec<Hash> = hits.iter().map(posting_leaf).collect();
        let tree = MerkleTree::new(leaves);
        let proofs: Vec<_> = (0..hits.len())
            .map(|i| tree.proof(i).expect("every hit has an inclusion proof"))
            .collect();
        let response = QueryResponse {
            responder: self.responder,
            hits,
            postings_root: tree.root(),
            proofs,
            snapshot: query.snapshot.unwrap_or_else(|| self.index_root()),
            receipt: Receipt {
                responder: self.responder,
                requester: self.responder,
                nonce: query.nonce,
                epoch: Epoch::GENESIS,
                units: 0,
                signature: Vec::new(),
            },
        };
        serde_json::to_vec(&response).unwrap_or_default()
    }

    /// Number of documents the daemon's index holds.
    #[must_use]
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    fn answer_query(&self, request: &WireRequest<'_>, query: &Query) -> Vec<u8> {
        eprintln!(
            "DEBUG answer_query: index_len={} terms={:?}",
            self.index_len(),
            query.terms
        );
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

    /// Answer a decoded `Challenge` for a shard this daemon holds.
    ///
    /// The challenged leaf values and their proofs come from the shard's
    /// tree. A shard the daemon does not hold gets an empty frame — the
    /// verifier records that as a fault.
    #[allow(dead_code)]
    fn answer_challenge(&self, challenge: &Challenge) -> Vec<u8> {
        let Ok(shards) = self.shards.lock() else {
            return Vec::new();
        };
        let Some(tree) = shards.get(&challenge.shard) else {
            return Vec::new();
        };
        let response = answer_storage_challenge(tree, challenge);
        serde_json::to_vec(&response).unwrap_or_default()
    }

    /// Admit a signed [`CrawledDoc`] offered by the requester.
    #[allow(dead_code)]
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
    /// Settle any recorded cross-crawler disagreements with a re-fetch.
    ///
    /// Called on the node tick: it re-fetches each contested URL and records
    /// any crawler the re-fetch proves wrong as faulty, ready to be handed to
    /// the epoch's settlement as a PoC conflict slash. Returns the number of
    /// newly proven faults. The re-fetch is a real HTTP fetch canonicalized
    /// and hashed the same way the crawler produced the documents.
    #[allow(dead_code)]
    pub fn resolve_pending(&self, now_unix: i64, challenge_window_secs: i64) -> usize {
        let Ok(mut index) = self.index.lock() else {
            return 0;
        };
        index.resolve_conflicts(now_unix, challenge_window_secs, |url| {
            fetch_content_hash(url)
        })
    }

    /// The crawlers recorded as provably faulty by the last
    /// [`Self::resolve_pending`], ready to be handed to the epoch as PoC
    /// conflict faults.
    #[must_use]
    #[allow(dead_code)]
    pub fn faulty_crawlers(&self) -> Vec<argus_core::ids::NodeId> {
        let Ok(index) = self.index.lock() else {
            return Vec::new();
        };
        index.faulty_crawlers().to_vec()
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
        // The `Challenge` handler.
        if let Ok(challenge) = serde_json::from_slice::<Challenge>(request.payload) {
            return self.answer_challenge(&challenge);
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

    // A fmt subscriber writing to a shared buffer, with span creation enabled,
    // so a test can assert the span tree the answer path creates.
    #[derive(Clone, Default)]
    struct SharedWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn answering_a_query_creates_an_answer_query_span_with_the_hit_count() {
        use tracing_subscriber::fmt::format::FmtSpan;
        use tracing_subscriber::prelude::*;

        let buffer = SharedWriter::default();
        let reader = buffer.clone();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_writer(move || reader.clone())
                .with_ansi(false)
                .with_span_events(FmtSpan::NEW),
        );

        let (doc, crawler) = make_doc();
        let payload = payload_of(&doc);
        let responder = DaemonResponder::new(daemon_node());
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        assert!(!responder.respond(&request).is_empty());

        // Build a query for the term the doc contains and answer it under the
        // recorder subscriber.
        let query = Query {
            terms: vec!["argus".to_owned()],
            limit: 10,
            snapshot: None,
            nonce: 0,
        };
        let wire = serde_json::to_vec(&query).expect("query serializes");

        tracing::subscriber::with_default(subscriber, || {
            let _ = responder.answer_query_for(&wire);
        });

        let text =
            String::from_utf8(buffer.0.lock().expect("buffer").clone()).expect("log is utf8");
        // The span is created and the hit-count event fires under it. Assert on
        // the literal log lines so the failure message shows exactly what was
        // logged if something drifts.
        assert!(
            text.contains("answer_query: argus_node::serving: new"),
            "expected the answer_query span to be created, got:\n{text}"
        );
        assert!(
            text.contains("answer_query hit hits=1"),
            "expected the hit-count event under the span, got:\n{text}"
        );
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

    #[test]
    fn a_challenge_for_a_held_shard_is_answered_with_verifiable_openings() {
        use argus_core::ids::ShardId;
        use argus_core::wire::ChallengeResponse;
        use argus_storage::proofs::verify_storage_challenge;

        let (doc, crawler) = make_doc();
        let shard = ShardId(3);
        let leaves: Vec<Hash> = (0u32..64).map(|i| Hash::of(&i.to_le_bytes())).collect();
        let tree = MerkleTree::new(leaves.clone());
        let responder = DaemonResponder::new(daemon_node());
        responder.hold_shard(shard, leaves);

        let challenge = Challenge {
            shard,
            leaves: vec![0, 5, 63],
            epoch: Epoch(4),
            nonce: 42,
        };
        let payload = serde_json::to_vec(&challenge).expect("challenge is serializable");
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        let reply = responder.respond(&request);
        assert!(!reply.is_empty());
        let response: ChallengeResponse =
            serde_json::from_slice(&reply).expect("reply is a ChallengeResponse");
        assert_eq!(response.shard, shard);
        assert_eq!(response.nonce, challenge.nonce);
        assert_eq!(response.openings.len(), challenge.leaves.len());
        assert!(verify_storage_challenge(&challenge, &response, tree.root()).is_ok());
    }

    #[test]
    fn a_challenge_for_an_unknown_shard_gets_no_reply() {
        use argus_core::ids::ShardId;

        let (doc, crawler) = make_doc();
        let responder = DaemonResponder::new(daemon_node());
        let challenge = Challenge {
            shard: ShardId(9),
            leaves: vec![0, 1],
            epoch: Epoch(4),
            nonce: 7,
        };
        let payload = serde_json::to_vec(&challenge).expect("challenge is serializable");
        let request = request_for(&doc, Some(crawler.verifying_key()), &payload);
        assert!(responder.respond(&request).is_empty());
    }
}
