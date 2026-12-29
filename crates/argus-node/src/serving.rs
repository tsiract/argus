//! The daemon's per-request wire handlers (the serving half of the wire).
//!
//! The transport hands every inbound application request to the installed
//! [`WireResponder`] ([`argus_net::WireResponder`]). This module installs one
//! for the daemon: it decodes the request payload and answers it.
//!
//! This slice implements the `CrawledDoc` handler: a peer's signed document
//! is verified with the peer's recovered public key (the handshake-verified
//! [`WireRequest::peer_key`]) and, if the signature checks out and the
//! declared crawler identity matches, admitted into the daemon's index
//! (dedup by content hash). The reply echoes the admitted document; a
//! `BadSignature`, an undecodable payload, or a request without a peer key
//! gets an empty reply (the requester's request future resolves with an
//! empty frame, so nothing is admitted).
//!
//! The `Query` and `Challenge` handlers land in later slices; for now they
//! are not answered.

use std::sync::Mutex;

use argus_core::wire::CrawledDoc;
use argus_crawler::{Admission, Indexer};
use argus_net::{WireRequest, WireResponder};

/// The daemon's request responder: decodes inbound payloads and admits
/// signed [`CrawledDoc`]s into the daemon's index.
pub struct DaemonResponder {
    index: Mutex<Indexer>,
}

impl DaemonResponder {
    /// Create a responder with a fresh, empty index.
    #[must_use]
    pub fn new() -> Self {
        Self {
            index: Mutex::new(Indexer::new()),
        }
    }

    /// Number of documents the daemon's index holds.
    #[cfg(test)]
    #[must_use]
    pub fn index_len(&self) -> usize {
        self.index.lock().expect("index lock").len()
    }
}

impl WireResponder for DaemonResponder {
    fn respond(&self, request: &WireRequest<'_>) -> Vec<u8> {
        // Only the CrawledDoc payload is handled by this slice; anything
        // else is not answered yet (an empty frame comes back).
        let Ok(doc) = serde_json::from_slice::<CrawledDoc>(request.payload) else {
            return Vec::new();
        };
        // A document is only admitted if the request carries the peer's
        // verified public key; without it the signature cannot be checked.
        let Some(verifier) = request.peer_key else {
            return Vec::new();
        };
        let Ok(mut index) = self.index.lock() else {
            return Vec::new();
        };
        match index.admit(&doc, &verifier) {
            Admission::Indexed | Admission::Duplicate => {
                serde_json::to_vec(&doc).unwrap_or_default()
            }
            Admission::BadSignature => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::wire::Query;
    use argus_crawler::sign_doc;
    use argus_net::{Ed25519Signer, Ed25519Verifier, WireRequest};

    fn key(seed: u8) -> Ed25519Signer {
        Ed25519Signer::from_seed(&[seed; 32])
    }

    fn make_doc() -> (CrawledDoc, Ed25519Signer) {
        let crawler = key(9);
        let doc = sign_doc(
            b"hello argus",
            "https://example.com/a",
            1,
            Vec::new(),
            &crawler,
        );
        (doc, crawler)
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
        let responder = DaemonResponder::new();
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
        let responder = DaemonResponder::new();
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
        let responder = DaemonResponder::new();
        assert!(responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 0);
    }

    #[test]
    fn a_doc_signed_by_another_key_is_refused() {
        let (doc, _crawler) = make_doc();
        // The request claims a different (verifier's) identity.
        let payload = payload_of(&doc);
        let request = request_for(&doc, Some(key(1).verifying_key()), &payload);
        let responder = DaemonResponder::new();
        assert!(responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 0);
    }

    #[test]
    fn a_request_without_a_peer_key_is_refused() {
        let (doc, _crawler) = make_doc();
        let payload = payload_of(&doc);
        let request = request_for(&doc, None, &payload);
        let responder = DaemonResponder::new();
        assert!(responder.respond(&request).is_empty());
        assert_eq!(responder.index_len(), 0);
    }

    #[test]
    fn a_non_crawledoc_payload_is_not_answered() {
        let query = Query {
            terms: vec!["rust".to_owned()],
            limit: 1,
            snapshot: None,
            nonce: 0,
        };
        let payload = serde_json::to_vec(&query).expect("query is serializable");
        let (doc, _crawler) = make_doc();
        let request = request_for(&doc, None, &payload);
        let responder = DaemonResponder::new();
        assert!(responder.respond(&request).is_empty());
    }
}
