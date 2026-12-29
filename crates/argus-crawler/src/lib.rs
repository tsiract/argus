//! # argus-crawler
//!
//! Fetches the web, normalizes it into terms, and emits signed
//! [`argus_core::wire::CrawledDoc`] records for the index.
//!
//! Two responsibilities:
//! - [`normalize`] — tokenization/normalization: lowercase, strip punctuation,
//!   stem, drop stopwords. Normalization happens **here**, once, so every hoster
//!   and querier agrees on the term space (a querier normalizes its query the
//!   same way, guaranteeing it hashes to the same [`argus_core::ids::TermHash`]).
//! - the crawl loop — a politeness-aware front queue plus a content-hash
//!   "seen" set for deduplication.
//!
//! It also owns the two ways a page is understood before indexing:
//! - [`meta`] — extract the Google-signature metadata (title, description,
//!   robots, canonical, Open Graph, Twitter cards, JSON-LD, feed links);
//! - [`feed`] — discover and follow per-site RSS/Atom/JSON feeds, so a hoster
//!   ingests *new* items instead of blindly re-crawling.
//! - [`text`] — strip markup down to the visible text that actually gets indexed.
//! - [`robots`] — parse a site's `robots.txt` so a crawl obeys its `Disallow`
//!   rules and `Crawl-delay` instead of hammering pages it was told to leave.
//!
//! Anti-spam hook: crawl output is only *paid* after a challenge window (see
//! `docs/protocols/proof-of-crawl.md`), so spam farms cannot profit by flooding.
//!
//! [`poc`] closes the loop: it canonicalizes and hashes a fetched page, signs
//! the resulting [`argus_core::wire::CrawledDoc`], and admits signed documents
//! into the index (verify → dedup → store).

pub mod feed;
pub mod meta;
pub mod normalize;
pub mod poc;
pub mod robots;
pub mod text;

use std::collections::{HashSet, VecDeque};

use argus_core::crypto::Hash;

pub use feed::{
    Feed, FeedItem, FeedKind, FeedScheduler, FeedSubscription, FollowPolicy, parse_feed,
};
pub use meta::{FeedKindHint, FeedLink, PageMeta, Robots};
pub use normalize::normalize_terms;
pub use poc::{
    Admission, CANONICALIZATION_VERSION, Disagreement, Indexer, canonical_hash, canonicalize,
    fetch_content_hash, resolve_disagreement, sign_doc, signing_payload,
};
pub use robots::RobotsTxt;
pub use text::visible_text;

/// Politeness and scope limits for a crawler.
#[derive(Clone, Debug)]
pub struct CrawlPolicy {
    /// Per-host minimum delay between requests, in milliseconds.
    pub politeness_ms: u64,
    /// Maximum link depth from the seed set.
    pub max_depth: u32,
    /// Maximum bytes accepted per document.
    pub max_document_bytes: usize,
}

impl Default for CrawlPolicy {
    fn default() -> Self {
        Self {
            politeness_ms: 1_000,
            max_depth: 4,
            max_document_bytes: 5 * 1024 * 1024,
        }
    }
}

/// A simple FIFO frontier with content-hash dedup.
#[derive(Default)]
pub struct Frontier {
    queue: VecDeque<String>,
    seen: HashSet<Hash>,
}

impl Frontier {
    /// Create an empty frontier.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a URL unless its hash was already visited.
    pub fn push(&mut self, url: &str) {
        let key = Hash::of(url.as_bytes());
        if self.seen.insert(key) {
            self.queue.push_back(url.to_owned());
        }
    }

    /// Pop the next URL to fetch.
    pub fn pop(&mut self) -> Option<String> {
        self.queue.pop_front()
    }

    /// Whether the frontier holds work.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Number of URLs enqueued (post-dedup).
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontier_dedups() {
        let mut f = Frontier::new();
        f.push("https://example.com/a");
        f.push("https://example.com/a");
        assert_eq!(f.len(), 1);
    }
}
