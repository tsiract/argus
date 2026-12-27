//! Incremental index updates within an epoch.
//!
//! Crawls and retrievals produce writes *continuously*, but a committed root is
//! produced *once per epoch* at close. Those two rhythms are reconciled here:
//! [`EpochIndex`] buffers staged writes and applies them either
//!
//! - **continuously** — every write lands immediately, so the live root moves on
//!   each update (lowest latency, chattiest commitment), or
//! - **batched at close** — writes are held and applied together at
//!   [`flush`](EpochIndex::flush), so the root a reader sees is stable for the
//!   whole epoch (a coherent snapshot; the default for a commitment interval).
//!
//! Applying a write keeps the three structures in step: postings go into the
//! [`InvertedIndex`], the record and its outbound edges into the
//! [`ForwardIndex`], and a deletion additionally buries the content hash in the
//! [`TombstoneSet`] and prunes the graph. A `Put` of already-buried content is
//! refused, so a tombstone cannot be quietly undone by re-crawling the bytes.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, ShardId};
use argus_core::time::Epoch;

use crate::forward::{DocRecord, ForwardIndex};
use crate::inverted::{InvertedIndex, Posting};
use crate::links::LinkGraph;
use crate::tombstone::TombstoneSet;

/// How the index absorbs writes during an epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateMode {
    /// Apply each write immediately; the live root moves on every update.
    Continuous,
    /// Hold writes and apply them together at epoch close, so the root readers
    /// see is fixed for the epoch.
    BatchAtClose,
}

/// A pending write to the index.
#[derive(Clone, Debug)]
pub enum IndexUpdate {
    /// Insert (or replace) a document.
    Put(Box<DocRecord>),
    /// Retire a document: drop its postings, prune its edges, tombstone it.
    Remove(DocId),
}

/// An index for one epoch, with staged incremental updates.
#[derive(Clone, Debug)]
pub struct EpochIndex {
    epoch: Epoch,
    mode: UpdateMode,
    shard_count: u32,
    pending: Vec<IndexUpdate>,
    inverted: InvertedIndex,
    forward: ForwardIndex,
    tombstones: TombstoneSet,
}

impl EpochIndex {
    /// Start an empty index for `epoch` over `shard_count` shards.
    #[must_use]
    pub fn new(epoch: Epoch, mode: UpdateMode, shard_count: u32) -> Self {
        Self {
            epoch,
            mode,
            shard_count: shard_count.max(1),
            pending: Vec::new(),
            inverted: InvertedIndex::new(),
            forward: ForwardIndex::new(),
            tombstones: TombstoneSet::new(),
        }
    }

    /// The epoch this index is building.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Stage a write. In [`UpdateMode::Continuous`] it is applied at once; in
    /// [`UpdateMode::BatchAtClose`] it is buffered until [`flush`](Self::flush).
    pub fn stage(&mut self, update: IndexUpdate) {
        match self.mode {
            UpdateMode::Continuous => self.apply(update),
            UpdateMode::BatchAtClose => self.pending.push(update),
        }
    }

    /// Apply every buffered write, returning how many were applied. A no-op in
    /// [`UpdateMode::Continuous`] (nothing is ever buffered).
    pub fn flush(&mut self) -> usize {
        let applied = self.pending.len();
        for update in std::mem::take(&mut self.pending) {
            self.apply(update);
        }
        applied
    }

    /// Number of writes buffered but not yet applied.
    #[must_use]
    pub fn pending_updates(&self) -> usize {
        self.pending.len()
    }

    /// Apply a single write to the live structures.
    fn apply(&mut self, update: IndexUpdate) {
        match update {
            IndexUpdate::Put(record) => {
                // Never resurrect tombstoned content: identical bytes stay dead.
                if self.tombstones.is_buried(&record.content_hash) {
                    return;
                }
                let doc_id = record.doc_id;
                self.inverted.remove_doc(&doc_id);
                for (term, positions) in &record.terms {
                    self.inverted.insert(
                        *term,
                        Posting {
                            doc_id,
                            tf: positions.len() as u32,
                            positions: positions.clone(),
                        },
                    );
                }
                self.forward.put(*record);
            }
            IndexUpdate::Remove(doc_id) => {
                self.inverted.remove_doc(&doc_id);
                if let Some(record) = self.forward.remove(&doc_id) {
                    self.tombstones.bury(record.content_hash, self.epoch);
                }
            }
        }
    }

    /// The live inverted index.
    #[must_use]
    pub fn inverted(&self) -> &InvertedIndex {
        &self.inverted
    }

    /// The live forward index.
    #[must_use]
    pub fn forward(&self) -> &ForwardIndex {
        &self.forward
    }

    /// The tombstone set accumulated this epoch.
    #[must_use]
    pub fn tombstones(&self) -> &TombstoneSet {
        &self.tombstones
    }

    /// The content-anchored link graph implied by the current documents.
    #[must_use]
    pub fn link_graph(&self) -> LinkGraph {
        LinkGraph::from_forward(&self.forward)
    }

    /// Per-shard Merkle roots over the current postings.
    #[must_use]
    pub fn shard_roots(&self) -> BTreeMap<ShardId, Hash> {
        self.inverted.shard_roots(self.shard_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::ids::TermHash;

    fn record(url: &str, terms: &[&str]) -> DocRecord {
        DocRecord {
            doc_id: DocId::new(),
            source_url: url.to_owned(),
            content_hash: Hash::of(url.as_bytes()),
            fetched_at_unix: 0,
            terms: terms
                .iter()
                .enumerate()
                .map(|(i, t)| (TermHash::of(t), vec![i as u32]))
                .collect(),
            links: Vec::new(),
        }
    }

    #[test]
    fn continuous_applies_each_write_immediately() {
        let mut index = EpochIndex::new(Epoch(0), UpdateMode::Continuous, 8);
        let doc = record("https://a", &["rust"]);
        let id = doc.doc_id;
        index.stage(IndexUpdate::Put(Box::new(doc)));
        assert_eq!(index.pending_updates(), 0);
        assert!(index.forward().get(&id).is_some());
    }

    #[test]
    fn batch_holds_writes_until_flush() {
        let mut index = EpochIndex::new(Epoch(3), UpdateMode::BatchAtClose, 8);
        let doc = record("https://a", &["rust"]);
        let id = doc.doc_id;
        index.stage(IndexUpdate::Put(Box::new(doc)));
        assert!(
            index.forward().get(&id).is_none(),
            "not visible before close"
        );
        assert_eq!(index.pending_updates(), 1);
        assert_eq!(index.flush(), 1);
        assert!(index.forward().get(&id).is_some(), "visible after close");
        assert_eq!(index.pending_updates(), 0);
    }

    #[test]
    fn removal_prunes_and_tombstones() {
        let mut index = EpochIndex::new(Epoch(2), UpdateMode::Continuous, 8);
        let doc = record("https://a", &["rust"]);
        let id = doc.doc_id;
        let content = doc.content_hash;
        index.stage(IndexUpdate::Put(Box::new(doc)));
        index.stage(IndexUpdate::Remove(id));
        assert!(index.forward().get(&id).is_none());
        assert!(index.tombstones().is_buried(&content));
        // Postings for the removed doc are gone.
        assert!(index.inverted().lookup(TermHash::of("rust")).is_empty());
    }

    #[test]
    fn tombstoned_content_cannot_be_reindexed() {
        let mut index = EpochIndex::new(Epoch(1), UpdateMode::Continuous, 8);
        let first = record("https://a", &["rust"]);
        let content = first.content_hash;
        let first_id = first.doc_id;
        index.stage(IndexUpdate::Put(Box::new(first)));
        index.stage(IndexUpdate::Remove(first_id));
        assert!(index.tombstones().is_buried(&content));

        // A fresh crawl of the identical bytes is refused.
        let again = record("https://a", &["rust"]);
        assert_eq!(again.content_hash, content);
        let id = again.doc_id;
        index.stage(IndexUpdate::Put(Box::new(again)));
        assert!(index.forward().get(&id).is_none(), "content stays buried");
    }

    #[test]
    fn shard_roots_reflect_postings() {
        let mut index = EpochIndex::new(Epoch(0), UpdateMode::Continuous, 4);
        index.stage(IndexUpdate::Put(Box::new(record(
            "https://a",
            &["rust", "search"],
        ))));
        let roots = index.shard_roots();
        assert!(!roots.is_empty());
        assert_eq!(roots, index.shard_roots(), "roots are deterministic");
    }
}
