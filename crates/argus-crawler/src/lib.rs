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

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// A frontier shared by several crawler tasks (or processes behind a shared
/// backing). It dedups by URL hash — so two crawlers never fetch the same URL —
/// and enforces a per-host minimum interval, so they do not hammer one host.
///
/// The per-host clock is supplied by the caller (`pop` takes `now`) so the
/// behaviour is deterministic in tests; in production pass a monotonic clock.
/// A host that was fetched less than `delay` ago is left in the queue and `pop`
/// returns `None` (the caller should retry shortly), which is what lets a shared
/// frontier stay polite across concurrent crawlers.
#[derive(Clone)]
pub struct SharedFrontier {
    inner: Arc<Mutex<SharedInner>>,
    delay: Duration,
}

#[derive(Default)]
struct SharedInner {
    queue: VecDeque<String>,
    seen: HashSet<Hash>,
    /// Host -> the last instant a URL on it was returned.
    last_fetched: HashMap<String, Instant>,
}

impl SharedFrontier {
    /// Create a shared frontier that waits `delay` between fetches to one host.
    #[must_use]
    pub fn new(delay: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SharedInner::default())),
            delay,
        }
    }

    /// Enqueue a URL unless it was already queued or fetched (by anyone sharing
    /// this frontier).
    pub fn push(&self, url: &str) {
        let key = Hash::of(url.as_bytes());
        let mut inner = self.inner.lock().expect("frontier lock");
        if inner.seen.insert(key) {
            inner.queue.push_back(url.to_owned());
        }
    }

    /// The next URL whose host has cooled off, marking it fetched now; `None` if
    /// the frontier is empty or every queued URL is still within its host's
    /// delay. The URL stays queued when it is not ready yet.
    pub fn pop(&self, now: Instant) -> Option<String> {
        let mut inner = self.inner.lock().expect("frontier lock");
        // Find the oldest URL whose host is polite; leave the rest queued.
        let idx = (0..inner.queue.len()).find(|&i| {
            let host = host_of(&inner.queue[i]);
            match inner.last_fetched.get(&host) {
                None => true,
                Some(last) => now.duration_since(*last) >= self.delay,
            }
        })?;
        let url = inner.queue.remove(idx)?;
        let host = host_of(&url);
        inner.last_fetched.insert(host, now);
        Some(url)
    }

    /// Number of URLs still queued (post-dedup).
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().expect("frontier lock").queue.len()
    }

    /// Whether the frontier holds no queued URL.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.lock().expect("frontier lock").queue.is_empty()
    }
}

/// The host of a URL (the part between `://` and the next `/`), lowercased so
/// `Example.com` and `example.com` share a politeness slot.
fn host_of(url: &str) -> String {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    let host = after_scheme.split('/').next().unwrap_or(after_scheme);
    host.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn frontier_dedups() {
        let mut f = Frontier::new();
        f.push("https://example.com/a");
        f.push("https://example.com/a");
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn shared_frontier_dedups_across_clones() {
        let f = SharedFrontier::new(Duration::from_secs(60));
        f.push("https://example.com/a");
        f.push("https://example.com/a"); // duplicate
        let clone = f.clone();
        clone.push("https://example.com/a"); // duplicate via the shared state
        assert_eq!(f.len(), 1, "a shared frontier dedups across clones");
    }

    #[test]
    fn shared_frontier_politeness_does_not_hammer_one_host() {
        let delay = Duration::from_secs(10);
        let f = SharedFrontier::new(delay);
        let t0 = Instant::now();
        f.push("https://a.test/1");
        f.push("https://a.test/2"); // same host
        f.push("https://b.test/1"); // different host

        // First fetch: the oldest a.test URL, and a.test is now marked fetched.
        assert_eq!(f.pop(t0), Some("https://a.test/1".to_owned()));
        // Immediately after, a.test is still cooling: the next pop must skip it
        // and serve the different host, not hammer a.test.
        assert_eq!(f.pop(t0), Some("https://b.test/1".to_owned()));
        // Now a.test/2 is still queued and a.test just fetched by b.test? No —
        // b.test is a different host; a.test/2 is still within its delay.
        assert_eq!(f.pop(t0), None, "a.test/2 must wait out its host's delay");
        // After the delay, a.test/2 is served.
        let t1 = t0 + delay;
        assert_eq!(f.pop(t1), Some("https://a.test/2".to_owned()));
        assert!(f.is_empty());
    }

    #[test]
    fn two_crawlers_sharing_a_frontier_never_double_fetch_or_hammer_a_host() {
        use std::collections::HashSet;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::Duration;

        let delay_ms = 50u64;
        let frontier = Arc::new(SharedFrontier::new(Duration::from_millis(delay_ms)));
        // Seed one host with many pages and another host with a few.
        for i in 0..20 {
            frontier.push(&format!("https://a.test/page{i}"));
        }
        for i in 0..5 {
            frontier.push(&format!("https://b.test/page{i}"));
        }

        // A shared, coarse clock both crawlers read.
        let clock = Arc::new(AtomicU64::new(0));
        let fetched: Arc<std::sync::Mutex<Vec<(String, u64)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));

        let worker =
            move |frontier: Arc<SharedFrontier>,
                  clock: Arc<AtomicU64>,
                  fetched: Arc<std::sync::Mutex<Vec<(String, u64)>>>| {
                loop {
                    // Advance the shared clock by the delay between attempts so the
                    // test is deterministic and fast.
                    clock.fetch_add(delay_ms, Ordering::SeqCst);
                    let now = Instant::now() + Duration::from_millis(clock.load(Ordering::SeqCst));
                    match frontier.pop(now) {
                        Some(url) => fetched
                            .lock()
                            .expect("fetched")
                            .push((url, clock.load(Ordering::SeqCst))),
                        None => {
                            if frontier.is_empty() {
                                break;
                            }
                            // Still cooling; yield and retry later.
                            std::thread::yield_now();
                        }
                    }
                }
            };

        let f1 = Arc::clone(&frontier);
        let c1 = Arc::clone(&clock);
        let r1 = Arc::clone(&fetched);
        let h1 = std::thread::spawn(move || worker(f1, c1, r1));
        let f2 = Arc::clone(&frontier);
        let c2 = Arc::clone(&clock);
        let r2 = Arc::clone(&fetched);
        let h2 = std::thread::spawn(move || worker(f2, c2, r2));
        h1.join().expect("worker 1");
        h2.join().expect("worker 2");

        let fetched = fetched.lock().expect("fetched");
        // Every queued URL was fetched exactly once (dedup across crawlers).
        let urls: HashSet<&str> = fetched.iter().map(|(u, _)| u.as_str()).collect();
        assert_eq!(
            urls.len(),
            25,
            "all 25 distinct URLs fetched once, got {}",
            urls.len()
        );
        // No URL was handed to two crawlers (the vec length equals the distinct count).
        assert_eq!(fetched.len(), 25, "no double-fetch, got {}", fetched.len());
        // Same-host fetches are at least `delay_ms` apart in clock time.
        let mut last_by_host: std::collections::HashMap<String, u64> =
            std::collections::HashMap::new();
        for (url, t) in fetched.iter() {
            let host = url
                .split("://")
                .nth(1)
                .unwrap_or(url)
                .split('/')
                .next()
                .unwrap_or("")
                .to_lowercase();
            if let Some(last) = last_by_host.get(&host) {
                assert!(
                    *t >= *last + delay_ms,
                    "host {host} fetched at {t} after {last}, less than {delay_ms}ms apart"
                );
            }
            last_by_host.insert(host, *t);
        }
    }

    #[test]
    fn shared_frontier_empty_is_empty() {
        let f = SharedFrontier::new(Duration::from_secs(1));
        assert!(f.is_empty());
        assert_eq!(f.pop(Instant::now()), None);
    }
}
