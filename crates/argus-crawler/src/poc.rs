//! Proof-of-Crawl (PoC) pipeline: fetched bytes → signed `CrawledDoc` → index.
//!
//! This module is the gate through which content enters the corpus
//! ([`docs/protocols/proof-of-crawl.md`]). It has two halves:
//!
//! - **produce** — [`canonicalize`] normalizes a fetched page into the single
//!   form that gets hashed ([`canonical_hash`]), so two honest crawlers of the
//!   same static page agree on one `content_hash`; [`sign_doc`] then builds and
//!   signs the [`CrawledDoc`].
//! - **admit** — [`Indexer::admit`] checks the crawler's signature, dedups by
//!   content hash, and stores the postings and forward record.
//!
//! Signatures ride the [`Signer`] seam in `argus-core`; the concrete Ed25519 key
//! type is wired by the transport layer, so this pipeline stays agnostic to the
//! signature scheme.

use std::collections::HashSet;

use argus_core::PROTOCOL_VERSION;
use argus_core::crypto::{Hash, Signer, Verifier};
use argus_core::ids::{DocId, TermHash};
use argus_core::wire::CrawledDoc;
use argus_index::{DocRecord, ForwardIndex, InvertedIndex, Posting};

use crate::normalize_terms;

/// Version of the canonicalization rule.
///
/// It is folded into [`canonical_hash`] so a change to how pages are
/// canonicalized cannot silently collide with hashes produced by an older rule:
/// the spec requires the canonical form be unambiguous and versioned.
pub const CANONICALIZATION_VERSION: u8 = 1;

/// Reduce raw page bytes to the deterministic form that is hashed.
///
/// The transform is deliberately conservative and total: line endings are
/// unified and every run of whitespace (including newlines) collapses to a
/// single space, with leading/trailing space trimmed. Two crawlers that fetched
/// the same static page and differ only in incidental whitespace therefore
/// produce byte-identical canonical output — the property the spec's "two
/// honest crawlers must arrive at the same `content_hash`" rule rests on.
///
/// Stripping richer volatile bits (session ids, ad slots, markup timestamps) is
/// a policy layer that sits *above* this byte-level rule; versioning above keeps
/// such changes auditable rather than silent.
#[must_use]
pub fn canonicalize(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out.into_bytes()
}

/// Content hash of a canonical form: BLAKE3 over the version tag and the bytes.
///
/// The [`CANONICALIZATION_VERSION`] tag means a rule change yields different
/// hashes for the same page, so hashes are never compared across rules.
#[must_use]
pub fn canonical_hash(canonical: &[u8]) -> Hash {
    let mut buf = Vec::with_capacity(canonical.len() + 1);
    buf.push(CANONICALIZATION_VERSION);
    buf.extend_from_slice(canonical);
    Hash::of(&buf)
}

/// The exact bytes a crawler signs: a fixed-order, length-prefixed encoding of
/// every [`CrawledDoc`] field except the signature itself.
///
/// Length prefixes make the encoding unambiguous — no two distinct documents can
/// encode to the same bytes by shifting a boundary between adjacent fields.
#[must_use]
pub fn signing_payload(doc: &CrawledDoc) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(doc.doc_id.0.as_bytes());
    push_len_prefixed(&mut out, doc.source_url.as_bytes());
    out.extend_from_slice(&doc.content_hash.0);
    out.extend_from_slice(&doc.fetched_at_unix.to_le_bytes());
    out.extend_from_slice(&(doc.terms.len() as u32).to_le_bytes());
    for (term, positions) in &doc.terms {
        out.extend_from_slice(&term.0.to_le_bytes());
        out.extend_from_slice(&(positions.len() as u32).to_le_bytes());
        for position in positions {
            out.extend_from_slice(&position.to_le_bytes());
        }
    }
    out.extend_from_slice(&(doc.links.len() as u32).to_le_bytes());
    for link in &doc.links {
        out.extend_from_slice(&link.0);
    }
    out.extend_from_slice(&doc.crawler.0.0);
    out
}

/// Build a signed [`CrawledDoc`] from a freshly fetched page.
///
/// Canonicalizes and hashes the raw bytes, normalizes the text into the shared
/// term space, and signs the result with `crawler`'s key.
#[must_use]
pub fn sign_doc(
    raw: &[u8],
    source_url: &str,
    fetched_at_unix: i64,
    links: Vec<Hash>,
    crawler: &impl Signer,
) -> CrawledDoc {
    let canonical = canonicalize(raw);
    let content_hash = canonical_hash(&canonical);
    let body = String::from_utf8_lossy(&canonical);
    let terms = normalize_terms(&body)
        .into_iter()
        .map(|(term, positions)| (TermHash::of(&term), positions))
        .collect();
    let mut doc = CrawledDoc {
        doc_id: DocId::new(),
        source_url: source_url.to_owned(),
        content_hash,
        fetched_at_unix,
        terms,
        links,
        crawler: crawler.node_id(),
        signature: Vec::new(),
    };
    doc.signature = crawler.sign(&signing_payload(&doc));
    doc
}

/// The result of offering a [`CrawledDoc`] to the [`Indexer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Signature checked out and the document entered the index.
    Indexed,
    /// Identical content was already held (deduplicated by content hash).
    Duplicate,
    /// The signature did not verify against the claimed crawler identity.
    BadSignature,
}

/// The PoC ingest: validates signed documents and stores them.
///
/// A document is admitted only if its signature verifies against its declared
/// crawler, and only once per content hash — re-crawls that find unchanged
/// content are dropped rather than duplicated.
#[derive(Default)]
pub struct Indexer {
    inverted: InvertedIndex,
    forward: ForwardIndex,
    seen: HashSet<Hash>,
}

impl Indexer {
    /// Create an empty indexer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Verify and admit a signed document.
    ///
    /// `crawler` is only *verified* against, never signed with, so it needs just
    /// the [`Verifier`] seam ([`Signer`] is a superset — a local crawler admits
    /// its own docs the same way). This is what lets a **hosting** node admit a
    /// document that another node crawled and signed: it holds the peer's public
    /// key, not its secret.
    pub fn admit(&mut self, doc: &CrawledDoc, crawler: &impl Verifier) -> Admission {
        if crawler.node_id() != doc.crawler
            || !crawler.verify(&signing_payload(doc), &doc.signature)
        {
            return Admission::BadSignature;
        }
        if self.seen.contains(&doc.content_hash) {
            return Admission::Duplicate;
        }
        for (term, positions) in &doc.terms {
            self.inverted.insert(
                *term,
                Posting {
                    doc_id: doc.doc_id,
                    tf: positions.len() as u32,
                    positions: positions.clone(),
                },
            );
        }
        self.forward.put(DocRecord {
            doc_id: doc.doc_id,
            source_url: doc.source_url.clone(),
            content_hash: doc.content_hash,
            fetched_at_unix: doc.fetched_at_unix,
            terms: doc.terms.clone(),
            links: doc.links.clone(),
        });
        self.seen.insert(doc.content_hash);
        Admission::Indexed
    }

    /// Postings for a raw term (normalized before lookup).
    #[must_use]
    pub fn postings(&self, term: &str) -> &[Posting] {
        self.inverted.lookup(TermHash::of(term))
    }

    /// The forward record for a document.
    #[must_use]
    pub fn document(&self, doc_id: &DocId) -> Option<&DocRecord> {
        self.forward.get(doc_id)
    }

    /// The source URL of a document, if held.
    ///
    /// The serving layer uses this to show an agent *where* a hit came from;
    /// without it a query answer could only carry a content hash.
    #[must_use]
    pub fn url(&self, doc_id: &DocId) -> Option<&str> {
        self.forward
            .get(doc_id)
            .map(|record| record.source_url.as_str())
    }

    /// Number of distinct documents held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.forward.len()
    }

    /// Whether the indexer holds no documents.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.forward.is_empty()
    }

    /// Merkle root over the whole index (a whole-corpus commitment).
    #[must_use]
    pub fn root(&self) -> Hash {
        self.inverted.shard_root()
    }
}

/// Append `bytes` preceded by a little-endian `u32` length.
fn push_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::ids::NodeId;

    /// A deterministic stand-in for a real signature scheme: tamper-evident and
    /// key-dependent, so the pipeline's verification logic is exercised without
    /// pulling in the (not-yet-wired) Ed25519 keys.
    struct TestSigner(u8);

    impl Signer for TestSigner {
        fn sign(&self, message: &[u8]) -> Vec<u8> {
            let mut buf = vec![self.0];
            buf.extend_from_slice(message);
            let mut signature = vec![self.0];
            signature.extend_from_slice(&Hash::of(&buf).0);
            signature
        }

        fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
            signature == self.sign(message)
        }

        fn node_id(&self) -> NodeId {
            NodeId(Hash::of(&[self.0]))
        }
    }

    // A node admitting a *peer's* doc only ever verifies, so the same
    // deterministic scheme serves as the verify-only side too.
    impl Verifier for TestSigner {
        fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
            Signer::verify(self, message, signature)
        }

        fn node_id(&self) -> NodeId {
            Signer::node_id(self)
        }
    }

    #[test]
    fn canonicalize_collapses_whitespace_and_line_endings() {
        assert_eq!(canonicalize(b"a  b\tc\n").as_slice(), b"a b c");
        assert_eq!(canonicalize(b"a\r\nb").as_slice(), b"a b");
        assert_eq!(canonicalize(b"  spaced  out  ").as_slice(), b"spaced out");
    }

    #[test]
    fn identical_pages_hash_identically() {
        let a = canonicalize(b"<p>hello   world</p>\n");
        let b = canonicalize(b"<p>hello world</p>");
        assert_eq!(canonical_hash(&a), canonical_hash(&b));
    }

    #[test]
    fn different_content_hashes_differently() {
        assert_ne!(
            canonical_hash(&canonicalize(b"one page")),
            canonical_hash(&canonicalize(b"another page"))
        );
    }

    #[test]
    fn hash_is_version_tagged() {
        let canonical = canonicalize(b"page");
        assert_ne!(canonical_hash(&canonical), Hash::of(&canonical));
    }

    #[test]
    fn signed_doc_admits_and_indexes() {
        let crawler = TestSigner(7);
        let doc = sign_doc(
            b"The Rust language is fast and safe",
            "https://example.com/rust",
            1_700_000_000,
            Vec::new(),
            &crawler,
        );

        let mut indexer = Indexer::new();
        assert_eq!(indexer.admit(&doc, &crawler), Admission::Indexed);
        assert_eq!(indexer.len(), 1);
        assert!(!indexer.is_empty());

        // The terms are in the shared term space and findable.
        let postings = indexer.postings("rust");
        assert_eq!(postings.len(), 1);
        assert_eq!(postings[0].doc_id, doc.doc_id);
        assert_eq!(postings[0].tf, 1);

        let record = indexer.document(&doc.doc_id).expect("record stored");
        assert_eq!(record.source_url, "https://example.com/rust");
        assert_eq!(record.content_hash, doc.content_hash);
    }

    #[test]
    fn tampered_document_fails_signature() {
        let crawler = TestSigner(7);
        let mut doc = sign_doc(b"original body", "https://e.com/a", 0, Vec::new(), &crawler);
        // A forger rewrites the URL after signing.
        doc.source_url = "https://evil.example/a".to_owned();

        let mut indexer = Indexer::new();
        assert_eq!(indexer.admit(&doc, &crawler), Admission::BadSignature);
        assert!(indexer.is_empty());
    }

    #[test]
    fn wrong_crawler_key_is_rejected() {
        let author = TestSigner(7);
        let impostor = TestSigner(9);
        let doc = sign_doc(b"body", "https://e.com/a", 0, Vec::new(), &author);

        let mut indexer = Indexer::new();
        // The impostor's key neither matches `doc.crawler` nor verifies.
        assert_eq!(indexer.admit(&doc, &impostor), Admission::BadSignature);
        assert!(indexer.is_empty());
    }

    #[test]
    fn duplicate_content_is_deduplicated() {
        let crawler = TestSigner(3);
        // Two fetches of the same bytes (ignoring whitespace) — two doc ids,
        // one content hash.
        let first = sign_doc(
            b"same   content\n",
            "https://e.com/x",
            0,
            Vec::new(),
            &crawler,
        );
        let second = sign_doc(b"same content", "https://e.com/y", 0, Vec::new(), &crawler);
        assert_ne!(first.doc_id, second.doc_id);
        assert_eq!(first.content_hash, second.content_hash);

        let mut indexer = Indexer::new();
        assert_eq!(indexer.admit(&first, &crawler), Admission::Indexed);
        assert_eq!(indexer.admit(&second, &crawler), Admission::Duplicate);
        assert_eq!(indexer.len(), 1, "duplicate content is not stored twice");
    }

    #[test]
    fn root_changes_as_content_enters() {
        let crawler = TestSigner(1);
        let mut indexer = Indexer::new();
        let empty = indexer.root();
        let doc = sign_doc(
            b"some indexable prose",
            "https://e.com/a",
            0,
            Vec::new(),
            &crawler,
        );
        indexer.admit(&doc, &crawler);
        assert_ne!(empty, indexer.root());
    }
}
