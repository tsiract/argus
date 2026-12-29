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

use std::collections::{HashMap, HashSet};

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
pub struct Indexer {
    inverted: InvertedIndex,
    forward: ForwardIndex,
    seen: HashSet<Hash>,
    /// URL -> the content hash first admitted for it. A second crawler's
    /// document for the same URL with a different hash is a disagreement the
    /// PoC resolver settles (see [`resolve_disagreement`]).
    urls: HashMap<String, Hash>,
    /// Provably faulty crawlers recorded so far, ready to be handed to the
    /// epoch's settlement (`Fault::poc_conflict`).
    faults: Vec<argus_core::ids::NodeId>,
    /// URL -> the first document admitted for it (kept to pair with a later
    /// different-hash document for the same URL).
    url_docs: HashMap<String, CrawledDoc>,
    /// Same-URL, different-hash doc pairs awaiting a re-fetch to settle.
    disagreements: Vec<(CrawledDoc, CrawledDoc)>,
}

impl Default for Indexer {
    fn default() -> Self {
        Self::new()
    }
}

impl Indexer {
    /// Create an empty indexer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inverted: InvertedIndex::default(),
            forward: ForwardIndex::default(),
            seen: HashSet::new(),
            urls: HashMap::new(),
            url_docs: HashMap::new(),
            faults: Vec::new(),
            disagreements: Vec::new(),
        }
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
        // Track URL -> first doc. A second crawler's different hash for the
        // same URL is a cross-crawler disagreement; record the pair. The
        // resolver settles it when a re-fetch is available (see
        // `resolve_conflicts`).
        match self.urls.get(&doc.source_url).copied() {
            Some(existing) if existing != doc.content_hash => {
                if let Some(first) = self.url_docs.get(&doc.source_url).cloned() {
                    self.disagreements.push((first, doc.clone()));
                }
            }
            Some(_) => {}
            None => {
                self.urls.insert(doc.source_url.clone(), doc.content_hash);
                self.url_docs.insert(doc.source_url.clone(), doc.clone());
            }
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

    /// Settle every recorded cross-crawler disagreement with a re-fetch.
    ///
    /// For each same-URL/different-hash doc pair, re-fetch the URL and run
    /// [`resolve_disagreement`]. A pair that resolves to a provable fault
    /// (`Resolved { faulty }`) records that crawler as faulty; pairs that stay
    /// pending or unresolved are kept for a later pass (not slashable without
    /// proof). Returns the number of newly proven faults.
    ///
    /// `re_fetch` is the peer's re-fetch of the URL; it returns the content
    /// hash the peer currently sees, or `None` if it cannot be fetched. The
    /// caller (a hoster or the node) wires a real fetch here; the resolver
    /// stays pure and testable.
    pub fn resolve_conflicts(
        &mut self,
        now_unix: i64,
        challenge_window_secs: i64,
        mut re_fetch: impl FnMut(&str) -> Option<Hash>,
    ) -> usize {
        let pairs: Vec<(CrawledDoc, CrawledDoc)> = self.disagreements.clone();
        let mut still = Vec::new();
        let mut proven = 0;
        for (first, second) in pairs {
            match resolve_disagreement(&first, &second, now_unix, challenge_window_secs, || {
                re_fetch(&first.source_url)
            }) {
                Disagreement::Resolved { faulty, .. } => {
                    if !self.faults.contains(&faulty) {
                        self.faults.push(faulty);
                    }
                    proven += 1;
                }
                // Still pending or unresolved: keep it for a later pass.
                Disagreement::Pending { .. } | Disagreement::Unresolved => {
                    still.push((first, second));
                }
                Disagreement::Consistent => {}
            }
        }
        self.disagreements = still;
        proven
    }

    /// The crawlers recorded as provably faulty by the last
    /// [`Self::resolve_conflicts`] (or prior admissions), ready to be handed to
    /// the epoch's settlement as `Fault::poc_conflict`.
    #[must_use]
    pub fn faulty_crawlers(&self) -> &[argus_core::ids::NodeId] {
        &self.faults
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

/// The outcome of resolving a cross-crawler disagreement for one URL.
///
/// Per [`docs/protocols/proof-of-crawl.md`], two crawlers reporting different
/// `content_hash` for the same URL is only a fault once a re-fetch settles it:
/// inside the challenge window the disagreement is *pending*, and a re-fetch
/// that matches one side proves the other side wrong (a provable fault). A
/// disagreement that still does not resolve is *unresolved* (not yet slashable).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Disagreement {
    /// Both docs carry the same content hash: no disagreement.
    Consistent,
    /// The docs differ but the re-fetch matches one side, so that side is
    /// proven honest and the other is a provable fault. Carries the honest
    /// crawler id and the faulty crawler id.
    ///
    /// The faulty side is slashed (its stake seized); the honest side is
    /// rewarded the crawl subsidy.
    Resolved {
        /// The crawler whose document matches the re-fetched truth.
        honest: argus_core::ids::NodeId,
        /// The crawler whose document does not match: provably faulty.
        faulty: argus_core::ids::NodeId,
    },
    /// The docs differ and the re-fetch is inside the challenge window or was
    /// not conclusive, so no fault is proven yet. A later re-fetch decides.
    Pending {
        /// The two crawlers that disagree.
        crawlers: [argus_core::ids::NodeId; 2],
    },
    /// The docs differ and the re-fetch still does not settle them within the
    /// window, so the disagreement is unresolved and not slashable yet.
    Unresolved,
}

/// Resolve two [`CrawledDoc`] records for the same URL that disagree on
/// `content_hash`.
///
/// `now_unix` is the current time; `challenge_window_secs` is how long after
/// the earlier fetch the disagreement may stay unresolved before a re-fetch
/// must settle it. `re_fetch` is the peer's re-fetch of the URL; it returns
/// the content hash the peer currently sees, or `None` if the page cannot be
/// re-fetched.
///
/// The logic follows the spec:
/// - same hash → [`Disagreement::Consistent`];
/// - different hashes → re-fetch and compare. If the re-fetch matches one
///   side, the other is a provable fault ([`Disagreement::Resolved`]);
/// - otherwise, if we are still inside the challenge window, [`Disagreement::Pending`];
/// - once the window has closed without a conclusive re-fetch,
///   [`Disagreement::Unresolved`] (not slashable: no proof).
#[must_use]
pub fn resolve_disagreement(
    first: &CrawledDoc,
    second: &CrawledDoc,
    now_unix: i64,
    challenge_window_secs: i64,
    re_fetch: impl FnOnce() -> Option<Hash>,
) -> Disagreement {
    debug_assert_eq!(first.source_url, second.source_url);
    if first.content_hash == second.content_hash {
        return Disagreement::Consistent;
    }
    // The two crawlers, in a stable order by id.
    let mut crawlers = [first.crawler, second.crawler];
    crawlers.sort();
    // Re-fetch and compare against each side's hash.
    if let Some(seen) = re_fetch() {
        if seen == first.content_hash && first.crawler != second.crawler {
            return Disagreement::Resolved {
                honest: first.crawler,
                faulty: second.crawler,
            };
        }
        if seen == second.content_hash && first.crawler != second.crawler {
            return Disagreement::Resolved {
                honest: second.crawler,
                faulty: first.crawler,
            };
        }
    }
    // The re-fetch is not conclusive (unavailable, or it matches neither side,
    // e.g. the page moved). Decide by the challenge window: inside it the
    // disagreement is still pending; once the window has closed without a
    // conclusive re-fetch, no specific crawler is proven faulty, so it is
    // unresolved and not slashable.
    let earlier = first.fetched_at_unix.min(second.fetched_at_unix);
    if now_unix - earlier < challenge_window_secs {
        Disagreement::Pending { crawlers }
    } else {
        // The window closed but we still hold no proof against a specific
        // crawler, so the disagreement is unresolved, not slashable.
        Disagreement::Unresolved
    }
}

/// Re-fetch `url` and return the content hash a peer currently sees.
///
/// This is the live re-fetch the PoC resolver needs: fetch the URL with an
/// HTTP client, run it through the same canonicalization and hashing as
/// [`sign_doc`], and return the resulting [`Hash`]. `None` if the fetch fails
/// or the body is not valid UTF-8 after lossy decoding. The canonicalization
/// is the one the crawler used, so a re-fetch of an unchanged static page
/// yields the same hash and settles the disagreement.
pub fn fetch_content_hash(url: &str) -> Option<Hash> {
    let response = reqwest::blocking::get(url).ok()?;
    if !response.status().is_success() {
        return None;
    }
    let raw = response.bytes().ok()?.to_vec();
    let canonical = canonicalize(&raw);
    Some(canonical_hash(&canonical))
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

    /// Two crawlers of the same static page agree on one hash: no disagreement.
    #[test]
    fn two_crawlers_of_the_same_page_are_consistent() {
        let crawler_a = TestSigner(1);
        let crawler_b = TestSigner(2);
        let doc_a = sign_doc(
            b"<p>same page</p>",
            "https://e.com/x",
            100,
            Vec::new(),
            &crawler_a,
        );
        let doc_b = sign_doc(
            b"<p>same page</p>",
            "https://e.com/x",
            200,
            Vec::new(),
            &crawler_b,
        );
        let outcome = resolve_disagreement(&doc_a, &doc_b, 300, 60, || Some(doc_a.content_hash));
        assert_eq!(outcome, Disagreement::Consistent);
    }

    /// A re-fetch that matches one side proves the other is faulty.
    #[test]
    fn a_refetch_matching_one_side_resolves_the_other_as_faulty() {
        let honest = TestSigner(1);
        let faulty = TestSigner(2);
        let good = sign_doc(
            b"<p>true page</p>",
            "https://e.com/y",
            100,
            Vec::new(),
            &honest,
        );
        let lie = sign_doc(
            b"<p>censored page</p>",
            "https://e.com/y",
            120,
            Vec::new(),
            &faulty,
        );
        assert_ne!(good.content_hash, lie.content_hash);
        // The peer re-fetches and sees the honest side's content.
        let outcome = resolve_disagreement(&good, &lie, 200, 60, || Some(good.content_hash));
        match outcome {
            Disagreement::Resolved {
                honest: h,
                faulty: f,
            } => {
                assert_eq!(h, argus_core::crypto::Signer::node_id(&honest));
                assert_eq!(f, argus_core::crypto::Signer::node_id(&faulty));
            }
            other => panic!("expected Resolved, got {other:?}"),
        }
    }

    /// Inside the challenge window with no re-fetch, the disagreement is pending.
    #[test]
    fn a_disagreement_inside_the_window_is_pending() {
        let crawler_a = TestSigner(1);
        let crawler_b = TestSigner(2);
        let doc_a = sign_doc(
            b"<p>page</p>",
            "https://e.com/z",
            1000,
            Vec::new(),
            &crawler_a,
        );
        let doc_b = sign_doc(
            b"<p>other</p>",
            "https://e.com/z",
            1010,
            Vec::new(),
            &crawler_b,
        );
        // now is only 20s after the earlier fetch; window is 60s.
        let outcome = resolve_disagreement(&doc_a, &doc_b, 1020, 60, || None);
        assert!(matches!(outcome, Disagreement::Pending { .. }));
    }

    /// After the window with no conclusive re-fetch, the disagreement is
    /// unresolved (not slashable: no proof against a specific crawler).
    #[test]
    fn a_disagreement_after_the_window_without_proof_is_unresolved() {
        let crawler_a = TestSigner(1);
        let crawler_b = TestSigner(2);
        let doc_a = sign_doc(
            b"<p>page</p>",
            "https://e.com/w",
            1000,
            Vec::new(),
            &crawler_a,
        );
        let doc_b = sign_doc(
            b"<p>other</p>",
            "https://e.com/w",
            1010,
            Vec::new(),
            &crawler_b,
        );
        // now is far after the window; the re-fetch matches neither side.
        let outcome = resolve_disagreement(&doc_a, &doc_b, 5000, 60, || Some(Hash::of(b"third")));
        assert_eq!(outcome, Disagreement::Unresolved);
    }

    /// A re-fetch that matches neither side is pending, not a fault.
    #[test]
    fn a_refetch_matching_neither_side_is_pending() {
        let crawler_a = TestSigner(1);
        let crawler_b = TestSigner(2);
        let doc_a = sign_doc(
            b"<p>page</p>",
            "https://e.com/v",
            1000,
            Vec::new(),
            &crawler_a,
        );
        let doc_b = sign_doc(
            b"<p>other</p>",
            "https://e.com/v",
            1010,
            Vec::new(),
            &crawler_b,
        );
        let outcome = resolve_disagreement(&doc_a, &doc_b, 1020, 60, || Some(Hash::of(b"moved")));
        assert!(matches!(outcome, Disagreement::Pending { .. }));
    }

    /// Admitting a second crawler's different doc for one URL records a
    /// disagreement; resolving it with a re-fetch that matches the honest side
    /// slashes the faulty crawler.
    #[test]
    fn resolve_conflicts_slashes_the_proven_faulty_crawler() {
        let honest = TestSigner(1);
        let faulty = TestSigner(2);
        let good = sign_doc(
            b"<p>true page</p>",
            "https://e.com/r",
            100,
            Vec::new(),
            &honest,
        );
        let lie = sign_doc(
            b"<p>censored page</p>",
            "https://e.com/r",
            120,
            Vec::new(),
            &faulty,
        );
        let mut indexer = Indexer::new();
        assert_eq!(indexer.admit(&good, &honest), Admission::Indexed);
        assert_eq!(indexer.admit(&lie, &faulty), Admission::Indexed);
        assert!(
            indexer.faulty_crawlers().is_empty(),
            "no fault before a re-fetch"
        );
        // Re-fetch sees the honest content; the faulty crawler is proven wrong.
        let proven = indexer.resolve_conflicts(200, 60, |url| {
            assert_eq!(url, "https://e.com/r");
            Some(good.content_hash)
        });
        assert_eq!(proven, 1);
        assert_eq!(
            indexer.faulty_crawlers(),
            &[argus_core::crypto::Signer::node_id(&faulty)]
        );
    }

    /// Inside the window with no re-fetch, the disagreement stays pending and
    /// no fault is recorded.
    #[test]
    fn resolve_conflicts_inside_the_window_records_no_fault() {
        let honest = TestSigner(1);
        let faulty = TestSigner(2);
        let good = sign_doc(b"<p>page</p>", "https://e.com/s", 1000, Vec::new(), &honest);
        let lie = sign_doc(
            b"<p>other</p>",
            "https://e.com/s",
            1010,
            Vec::new(),
            &faulty,
        );
        let mut indexer = Indexer::new();
        indexer.admit(&good, &honest);
        indexer.admit(&lie, &faulty);
        let proven = indexer.resolve_conflicts(1020, 60, |_| None);
        assert_eq!(proven, 0);
        assert!(indexer.faulty_crawlers().is_empty());
    }

    /// An inconclusive re-fetch after the window is unresolved, so no fault is
    /// recorded (only proven faults are slashable).
    #[test]
    fn resolve_conflicts_without_proof_records_no_fault() {
        let honest = TestSigner(1);
        let faulty = TestSigner(2);
        let good = sign_doc(b"<p>page</p>", "https://e.com/t", 1000, Vec::new(), &honest);
        let lie = sign_doc(
            b"<p>other</p>",
            "https://e.com/t",
            1010,
            Vec::new(),
            &faulty,
        );
        let mut indexer = Indexer::new();
        indexer.admit(&good, &honest);
        indexer.admit(&lie, &faulty);
        // Re-fetch matches neither side; the window has closed, so unresolved.
        let proven = indexer.resolve_conflicts(5000, 60, |_| Some(Hash::of(b"moved")));
        assert_eq!(proven, 0);
        assert!(indexer.faulty_crawlers().is_empty());
    }

    /// Live re-fetch: a local HTTP server serves the honest page; a lie for the
    /// same URL is admitted, and the resolver's real fetch proves the lie
    /// faulty. This exercises `fetch_content_hash` end to end.
    #[test]
    fn a_live_refetch_proves_the_lie_faulty() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        // Serve the honest page on a local port; answer one request, then exit.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let honest_body: &[u8] = b"<p>the true page content</p>";
        let server = thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Read until the end of the headers.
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
        });

        let honest = TestSigner(1);
        let faulty = TestSigner(2);
        let url = format!("http://{addr}/page");
        let good = sign_doc(
            b"<p>the true page content</p>",
            &url,
            100,
            Vec::new(),
            &honest,
        );
        let lie = sign_doc(b"<p>a censored version</p>", &url, 120, Vec::new(), &faulty);
        let mut indexer = Indexer::new();
        indexer.admit(&good, &honest);
        indexer.admit(&lie, &faulty);
        assert!(indexer.faulty_crawlers().is_empty());
        // The live re-fetch (real HTTP) proves the lie faulty.
        let proven = indexer.resolve_conflicts(200, 60, fetch_content_hash);
        assert_eq!(proven, 1);
        assert_eq!(
            indexer.faulty_crawlers(),
            &[argus_core::crypto::Signer::node_id(&faulty)]
        );
        server.join().ok();
    }
}
