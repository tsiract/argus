//! Forward index: full document records and the link graph.
//!
//! The inverted index answers "which documents contain this term?". The forward
//! index answers the reverse — "what is this document, and what does it link
//! to?" — and feeds two things:
//! - provenance display (source URL, content hash, crawl time) for agents;
//! - the link graph, over which a PageRank-like trust score is computed. Because
//!   links point at *content hashes*, you cannot fabricate a link without
//!   producing the linked content — a key anti-spam property.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, TermHash};

/// A stored document's metadata and forward postings.
#[derive(Clone, Debug)]
pub struct DocRecord {
    /// Document identity.
    pub doc_id: DocId,
    /// Canonical source URL (provenance).
    pub source_url: String,
    /// Content hash of the body.
    pub content_hash: Hash,
    /// When it was fetched (wall clock, informational).
    pub fetched_at_unix: i64,
    /// Terms found, with positions.
    pub terms: Vec<(TermHash, Vec<u32>)>,
    /// Outbound links, by target content hash.
    pub links: Vec<Hash>,
}

/// The forward store.
#[derive(Default)]
pub struct ForwardIndex {
    docs: BTreeMap<DocId, DocRecord>,
    /// Reverse link graph: content hash -> documents linking to it.
    inbound: BTreeMap<Hash, Vec<DocId>>,
}

impl ForwardIndex {
    /// Create an empty forward index.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Store a document and record its outbound links.
    pub fn put(&mut self, record: DocRecord) {
        for target in &record.links {
            self.inbound.entry(*target).or_default().push(record.doc_id);
        }
        self.docs.insert(record.doc_id, record);
    }

    /// Fetch a document record.
    #[must_use]
    pub fn get(&self, doc_id: &DocId) -> Option<&DocRecord> {
        self.docs.get(doc_id)
    }

    /// Number of documents linking to `target`.
    #[must_use]
    pub fn inbound_count(&self, target: &Hash) -> usize {
        self.inbound.get(target).map_or(0, Vec::len)
    }

    /// Number of documents held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    /// Whether the store is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }
}
