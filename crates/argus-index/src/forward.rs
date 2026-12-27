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
#[derive(Clone, Debug, Default)]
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

    /// Iterate over every stored document, in document-id order.
    pub fn iter(&self) -> impl Iterator<Item = &DocRecord> {
        self.docs.values()
    }

    /// Remove a document and every inbound edge that pointed at it, returning
    /// the removed record. Used when a document is tombstoned: the forward
    /// record and its links must not linger in the graph.
    pub fn remove(&mut self, doc_id: &DocId) -> Option<DocRecord> {
        let removed = self.docs.remove(doc_id)?;
        let mut emptied = Vec::new();
        for target in &removed.links {
            if let Some(list) = self.inbound.get_mut(target) {
                list.retain(|d| d != doc_id);
                if list.is_empty() {
                    emptied.push(*target);
                }
            }
        }
        for target in emptied {
            self.inbound.remove(&target);
        }
        Some(removed)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn record(url: &str, target: Hash) -> DocRecord {
        DocRecord {
            doc_id: DocId::new(),
            source_url: url.to_owned(),
            content_hash: Hash::of(url.as_bytes()),
            fetched_at_unix: 0,
            terms: Vec::new(),
            links: vec![target],
        }
    }

    #[test]
    fn iter_yields_every_document() {
        let mut index = ForwardIndex::new();
        let target = Hash::of(b"target");
        let a = record("https://a", target);
        let b = record("https://b", target);
        index.put(a.clone());
        index.put(b.clone());
        assert_eq!(index.iter().count(), 2);
    }

    #[test]
    fn remove_drops_the_document_and_its_inbound_edges() {
        let mut index = ForwardIndex::new();
        let target = Hash::of(b"target");
        let a = record("https://a", target);
        let id = a.doc_id;
        index.put(a);
        assert_eq!(index.inbound_count(&target), 1);

        let removed = index.remove(&id).expect("document was present");
        assert_eq!(removed.source_url, "https://a");
        assert!(index.get(&id).is_none());
        assert_eq!(index.inbound_count(&target), 0, "stale inbound edge pruned");
        assert!(index.is_empty());
        assert!(index.remove(&id).is_none(), "second removal is a no-op");
    }
}
