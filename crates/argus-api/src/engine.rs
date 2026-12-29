//! The **local** search engine: a self-contained, single-node index.
//!
//! This is the "host your own search engine" mode. There is no consensus, no
//! sharding, and **no earning** — just one process, one index, on your own box.
//! It reuses the *same* building blocks as the network so behavior is
//! consistent:
//!
//! - [`argus_crawler::PageMeta`] extracts the Google-signature metadata;
//! - [`argus_crawler::visible_text`] strips markup to the indexable text;
//! - [`argus_crawler::normalize_terms`] maps text into the shared term space;
//! - [`argus_index::InvertedIndex`] stores the postings;
//! - [`argus_query::rank::bm25`] scores relevance, blended with a **site
//!   optimization** term ([`argus_query::score_optimization`]) tracked per site,
//!   and a **content-anchored trust** term ([`argus_query::TrustGraph`]) built
//!   from the outbound links between indexed documents.
//!
//! Feeds are followed per site through [`argus_crawler::feed::FeedScheduler`],
//! so a local engine stays current without blind re-crawling.
//!
//! Ranked responses are **memoized** per `(query, limit, index root)`. The index
//! root is a Merkle commitment over the whole index, so any re-index changes it
//! and retires the stale entry automatically — there is no explicit flush.

use std::collections::{BTreeMap, BTreeSet};

use argus_core::crypto::Hash;
use argus_core::ids::{DocId, TermHash};
use argus_crawler::feed::{FeedItem, FeedScheduler, FeedSubscription, FollowPolicy};
use argus_crawler::{FeedKindHint, PageMeta, normalize_terms, visible_text};
use argus_index::{InvertedIndex, Posting};
use argus_query::rank::{RankConfig, bm25};
use argus_query::{
    Component, OptimizationConfig, SiteBook, SiteProfile, SiteSignals, TrustConfig, TrustGraph,
    TrustScores, combined_score, effective_quality, score_optimization,
};

/// Upper bound on cached responses. When full the cache is cleared before the
/// next insert, so it can never grow without bound under a flood of distinct
/// queries.
const CACHE_CAPACITY: usize = 1024;

/// A cache identity: the canonicalized query, the result cap, and the index
/// root the answer was computed against. Folding the root in means a mutation
/// changes every key at once — stale responses become unreachable, not just
/// invalid.
type ResponseKey = (String, usize, Hash);

/// A document held by the local engine.
pub(crate) struct LocalDoc {
    /// Canonical source URL.
    pub(crate) url: String,
    /// Best title (Open Graph → Twitter → `<title>`).
    pub(crate) title: Option<String>,
    /// Best description/snippet.
    pub(crate) description: Option<String>,
    /// The indexed body text. Retained so the engine can be snapshotted and
    /// restored (the snapshot re-indexes from it, reproducing the postings).
    pub(crate) body: String,
    /// Content hash of the indexed bytes.
    pub(crate) content_hash: Hash,
    /// Fetch time (Unix seconds).
    pub(crate) fetched_at_unix: i64,
    /// Indexed token count (BM25 document length).
    pub(crate) token_len: u32,
    /// Feed URL this document arrived through, if any.
    pub(crate) from_feed: Option<String>,
    /// Resolved outbound link URLs (from `<a href>`), for the trust graph.
    pub(crate) links: Vec<String>,
    /// On-page optimization signals captured at index time.
    pub(crate) signals: SiteSignals,
}

/// The result of trying to index one page or item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IndexOutcome {
    /// A new or updated document was stored.
    Indexed,
    /// The page asked not to be indexed (`robots: noindex`).
    SkippedRobots,
    /// Nothing indexable was found.
    SkippedEmpty,
    /// Identical content was already present.
    Unchanged,
}

impl IndexOutcome {
    /// A short machine-readable label.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::SkippedRobots => "skipped_robots",
            Self::SkippedEmpty => "skipped_empty",
            Self::Unchanged => "unchanged",
        }
    }
}

/// A ranked result returned to the UI.
#[derive(Clone, Debug)]
pub(crate) struct LocalHit {
    /// Source URL.
    pub(crate) url: String,
    /// Display title.
    pub(crate) title: Option<String>,
    /// Display snippet.
    pub(crate) description: Option<String>,
    /// Final blended score (text + trust + site quality).
    pub(crate) score: f32,
    /// Normalized text-relevance term (`0..1`).
    pub(crate) text_score: f32,
    /// Content-anchored trust term (`0..1`) from the link graph.
    pub(crate) trust: f32,
    /// Effective site-optimization term (`0..1`, page blended with site).
    pub(crate) quality: f32,
    /// The site's mean optimization across its indexed pages (`0..1`).
    pub(crate) site_quality: f32,
    /// Per-component breakdown of the page's optimization score.
    pub(crate) breakdown: Vec<Component>,
    /// Content hash (hex) for provenance.
    pub(crate) content_hash: String,
    /// Feed URL this hit came from, if any.
    pub(crate) from_feed: Option<String>,
    /// Fetch time (Unix seconds).
    pub(crate) fetched_at_unix: i64,
}

/// A snapshot of engine size, for `/stats`.
#[derive(Clone, Debug)]
pub(crate) struct EngineStats {
    /// Indexed documents.
    pub(crate) documents: usize,
    /// Distinct terms.
    pub(crate) terms: usize,
    /// Total postings.
    pub(crate) postings: usize,
    /// Feed subscriptions.
    pub(crate) feeds: usize,
    /// Distinct sites tracked.
    pub(crate) sites: usize,
    /// Hex Merkle root committing the whole index — the identity cached
    /// responses are pinned to.
    pub(crate) index_root: String,
    /// Responses served from the cache since start.
    pub(crate) cache_hits: u64,
    /// Queries ranked from scratch since start.
    pub(crate) cache_misses: u64,
    /// Cached responses currently held (bounded by [`CACHE_CAPACITY`]).
    pub(crate) cache_entries: usize,
}

/// The single-node engine.
pub(crate) struct LocalEngine {
    inverted: InvertedIndex,
    docs: BTreeMap<DocId, LocalDoc>,
    by_url: BTreeMap<String, DocId>,
    total_tokens: u64,
    rank: RankConfig,
    optimization: OptimizationConfig,
    sites: SiteBook,
    feeds: FeedScheduler,
    /// Monotonic counter bumped on every index mutation. It guards
    /// [`LocalEngine::index_root`]'s memo so the commitment is recomputed only
    /// after the index actually changes.
    epoch: u64,
    /// Memoized index commitment: `(epoch, root)`.
    root_memo: Option<(u64, Hash)>,
    /// Ranked responses keyed by `(query, limit, index_root)`.
    cache: BTreeMap<ResponseKey, Vec<LocalHit>>,
    /// Responses served from the cache since start.
    cache_hits: u64,
    /// Queries ranked from scratch since start.
    cache_misses: u64,
}

impl Default for LocalEngine {
    fn default() -> Self {
        Self::new(FollowPolicy::default())
    }
}

/// One document in a snapshot: everything needed to re-create it and rebuild
/// the inverted index, so a restored engine matches the original.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SnapshotDoc {
    pub(crate) url: String,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) body: String,
    pub(crate) content_hash: Hash,
    pub(crate) fetched_at_unix: i64,
    pub(crate) token_len: u32,
    pub(crate) from_feed: Option<String>,
    pub(crate) links: Vec<String>,
    pub(crate) signals: SiteSignals,
}

/// The whole local index: its documents, in a stable order.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Snapshot {
    docs: Vec<SnapshotDoc>,
}

impl Snapshot {
    /// Number of documents in the snapshot.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.docs.len()
    }
}

impl LocalEngine {
    /// Capture the index as a serializable snapshot (the documents and the
    /// body text needed to rebuild the postings). The feed scheduler and the
    /// reputation book are live state and are not part of the searchable index.
    pub(crate) fn snapshot(&self) -> Snapshot {
        let mut docs: Vec<SnapshotDoc> = self
            .docs
            .values()
            .map(|d| SnapshotDoc {
                url: d.url.clone(),
                title: d.title.clone(),
                description: d.description.clone(),
                body: d.body.clone(),
                content_hash: d.content_hash,
                fetched_at_unix: d.fetched_at_unix,
                token_len: d.token_len,
                from_feed: d.from_feed.clone(),
                links: d.links.clone(),
                signals: d.signals,
            })
            .collect();
        // Stable order so two snapshots of equal content are byte-identical.
        docs.sort_by(|a, b| a.url.cmp(&b.url));
        Snapshot { docs }
    }

    /// Rebuild an engine from a snapshot, re-indexing each document from its
    /// stored body so the postings (and the index root) are reproduced.
    pub(crate) fn from_snapshot(snap: &Snapshot) -> Self {
        let mut engine = Self::new(FollowPolicy::default());
        for (i, doc) in snap.docs.iter().enumerate() {
            // Sequential, deterministic ids so a restored index rebuilds the
            // same postings (and the same root) every time.
            let doc_id = DocId::from_number(i as u128);
            engine.index_doc_with_id(
                doc_id,
                &doc.url,
                doc.title.clone(),
                doc.description.clone(),
                &doc.body,
                doc.content_hash,
                doc.fetched_at_unix,
                doc.from_feed.clone(),
                doc.links.clone(),
                doc.signals,
            );
        }
        engine
    }
}

impl LocalEngine {
    /// Create an empty engine.
    pub(crate) fn new(policy: FollowPolicy) -> Self {
        Self {
            inverted: InvertedIndex::new(),
            docs: BTreeMap::new(),
            by_url: BTreeMap::new(),
            total_tokens: 0,
            rank: RankConfig::default(),
            optimization: OptimizationConfig::default(),
            sites: SiteBook::new(),
            feeds: FeedScheduler::new(policy),
            epoch: 0,
            root_memo: None,
            cache: BTreeMap::new(),
            cache_hits: 0,
            cache_misses: 0,
        }
    }

    /// Index a fetched HTML page.
    pub(crate) fn index_page(
        &mut self,
        url: &str,
        html: &str,
        now_unix: i64,
        from_feed: Option<String>,
    ) -> IndexOutcome {
        let meta = PageMeta::parse(html);
        if !meta.indexable() {
            return IndexOutcome::SkippedRobots;
        }
        let mut body = meta.indexable_text();
        let visible = visible_text(html);
        if !visible.is_empty() {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&visible);
        }
        self.store(
            url,
            meta.effective_title().map(str::to_owned),
            meta.effective_description().map(str::to_owned),
            &body,
            Hash::of(html.as_bytes()),
            now_unix,
            from_feed,
            resolve_links(url, &meta.links),
            page_signals(&meta, html, url),
        )
    }

    /// Index a feed item directly, without fetching its linked page. Used when
    /// the follow policy prefers the feed's own summary.
    pub(crate) fn index_item(
        &mut self,
        item: &FeedItem,
        now_unix: i64,
        from_feed: Option<String>,
    ) -> IndexOutcome {
        let Some(url) = item.link.as_deref() else {
            return IndexOutcome::SkippedEmpty;
        };
        let title = item.title.clone().unwrap_or_default();
        let summary = item.summary.clone().unwrap_or_default();
        let body = format!(
            "{title} {summary} {}",
            item.content.clone().unwrap_or_default()
        );
        let description = (!summary.is_empty()).then_some(summary);
        let signals = item_signals(item, url, from_feed.as_deref());
        self.store(
            url,
            (!title.is_empty()).then_some(title),
            description,
            &body,
            Hash::of(item.indexable_text().as_bytes()),
            now_unix,
            from_feed,
            Vec::new(),
            signals,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn store(
        &mut self,
        url: &str,
        title: Option<String>,
        description: Option<String>,
        body: &str,
        content_hash: Hash,
        now_unix: i64,
        from_feed: Option<String>,
        links: Vec<String>,
        signals: SiteSignals,
    ) -> IndexOutcome {
        self.index_doc_with_id(
            DocId::new(),
            url,
            title,
            description,
            body,
            content_hash,
            now_unix,
            from_feed,
            links,
            signals,
        )
    }

    /// Index a document under a caller-chosen `doc_id`. The snapshot restore
    /// path uses this with sequential ids so a restored index is reproducible
    /// (the live path mints a time-ordered id per insert).
    #[allow(clippy::too_many_arguments)]
    fn index_doc_with_id(
        &mut self,
        doc_id: DocId,
        url: &str,
        title: Option<String>,
        description: Option<String>,
        body: &str,
        content_hash: Hash,
        now_unix: i64,
        from_feed: Option<String>,
        links: Vec<String>,
        mut signals: SiteSignals,
    ) -> IndexOutcome {
        if let Some(existing) = self.by_url.get(url).and_then(|id| self.docs.get(id)) {
            if existing.content_hash == content_hash {
                return IndexOutcome::Unchanged;
            }
        }

        let terms = normalize_terms(body);
        let token_len: u32 = terms
            .iter()
            .map(|(_, positions)| positions.len() as u32)
            .sum();
        if token_len == 0 {
            return IndexOutcome::SkippedEmpty;
        }

        // Fill the content-derived signals the caller could not know, then score.
        signals.content_tokens = token_len;
        signals.dominant_term_ratio = dominant_ratio(&terms, token_len);
        let quality = score_optimization(&signals, &self.optimization).total;

        self.evict(url);
        for (term, positions) in &terms {
            self.inverted.insert(
                TermHash::of(term),
                Posting {
                    doc_id,
                    tf: positions.len() as u32,
                    positions: positions.clone(),
                },
            );
        }
        self.total_tokens += u64::from(token_len);
        self.docs.insert(
            doc_id,
            LocalDoc {
                url: url.to_owned(),
                title,
                description,
                body: body.to_owned(),
                content_hash,
                fetched_at_unix: now_unix,
                token_len,
                from_feed,
                links,
                signals,
            },
        );
        self.by_url.insert(url.to_owned(), doc_id);
        self.sites
            .observe(&origin_of(url), quality, signals.feed, signals.https);
        // The index changed: retire the memoized root and every cached response.
        self.touch();
        IndexOutcome::Indexed
    }

    /// Drop any previous version of `url` so re-crawls do not leave stale
    /// postings behind.
    fn evict(&mut self, url: &str) {
        if let Some(old) = self.by_url.remove(url) {
            self.inverted.remove_doc(&old);
            if let Some(doc) = self.docs.remove(&old) {
                self.total_tokens = self.total_tokens.saturating_sub(u64::from(doc.token_len));
                let quality = score_optimization(&doc.signals, &self.optimization).total;
                self.sites.retire(&origin_of(&doc.url), quality);
            }
        }
    }

    /// Rank documents for `query`, serving a memoized response when possible.
    ///
    /// The response is keyed by the canonicalized query, the result cap, and the
    /// current [`LocalEngine::index_root`]. A repeated query against an
    /// unchanged index therefore returns the identical ranked list without
    /// recomputing BM25 or the trust graph; any re-index changes the root and
    /// makes every earlier key unreachable, so a stale response can never be
    /// served.
    pub(crate) fn search(&mut self, query: &str, limit: usize) -> Vec<LocalHit> {
        let terms = normalize_terms(query);
        if terms.is_empty() || self.docs.is_empty() {
            return Vec::new();
        }
        let key = (canonical_query(&terms), limit, self.index_root());
        if let Some(cached) = self.cache.get(&key) {
            let hits = cached.clone();
            self.cache_hits = self.cache_hits.saturating_add(1);
            return hits;
        }
        self.cache_misses = self.cache_misses.saturating_add(1);

        let hits = self.rank_hits(&terms, limit);
        if self.cache.len() >= CACHE_CAPACITY {
            self.cache.clear();
        }
        self.cache.insert(key, hits.clone());
        hits
    }

    /// Compute the ranked result list from scratch (the cache-miss path).
    ///
    /// BM25 is normalized across the candidate set, then blended with the site's
    /// optimization term and a content-anchored trust term. Trust is recomputed
    /// from the current link graph — a pure function of the committed index — so
    /// it reflects exactly the documents now held.
    fn rank_hits(&self, terms: &[(String, Vec<u32>)], limit: usize) -> Vec<LocalHit> {
        let n = self.docs.len() as f32;
        let avg_len = self.avg_len();
        let trust = self.trust_scores();

        let mut text: BTreeMap<DocId, f32> = BTreeMap::new();
        for (term, _) in terms {
            let postings = self.inverted.lookup(TermHash::of(term));
            let df = postings.len() as f32;
            for posting in postings {
                let Some(doc) = self.docs.get(&posting.doc_id) else {
                    continue;
                };
                let score = bm25(
                    &self.rank,
                    posting.tf as f32,
                    f32::from(u16::try_from(doc.token_len).unwrap_or(u16::MAX)),
                    avg_len,
                    df,
                    n,
                );
                *text.entry(posting.doc_id).or_insert(0.0) += score;
            }
        }
        let max_text = text.values().copied().fold(0.0_f32, f32::max);

        let mut hits: Vec<LocalHit> = text
            .into_iter()
            .filter_map(|(doc_id, raw_text)| {
                let doc = self.docs.get(&doc_id)?;
                let scored = score_optimization(&doc.signals, &self.optimization);
                let site_quality = self
                    .sites
                    .get(&origin_of(&doc.url))
                    .map_or(scored.total, SiteProfile::mean_quality);
                let quality = effective_quality(scored.total, site_quality);
                let text_score = if max_text > 0.0 {
                    (raw_text / max_text).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let trust_score = trust.get(&doc.content_hash);
                let score = combined_score(&self.rank, text_score, trust_score, quality);
                Some(LocalHit {
                    url: doc.url.clone(),
                    title: doc.title.clone(),
                    description: doc.description.clone(),
                    score,
                    text_score,
                    trust: trust_score,
                    quality,
                    site_quality,
                    breakdown: scored.components,
                    content_hash: doc.content_hash.to_string(),
                    from_feed: doc.from_feed.clone(),
                    fetched_at_unix: doc.fetched_at_unix,
                })
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.url.cmp(&b.url))
        });
        hits.truncate(limit);
        hits
    }

    /// A commitment to the current index contents: the Merkle root over every
    /// term's postings ([`InvertedIndex::shard_root`]).
    ///
    /// This is the identity a cached response is pinned to. It is memoized per
    /// [`LocalEngine::epoch`], so it is recomputed only after the index changes
    /// — never per query.
    fn index_root(&mut self) -> Hash {
        if let Some((epoch, root)) = self.root_memo
            && epoch == self.epoch
        {
            return root;
        }
        let root = self.inverted.shard_root();
        self.root_memo = Some((self.epoch, root));
        root
    }

    /// Mark the index as changed: advance the epoch so the memoized root and
    /// every cached response (all keyed by an older root) no longer match.
    fn touch(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
    }

    /// Recompute content-anchored trust over the current link graph.
    ///
    /// Nodes are the content hashes of indexed documents; an edge exists when a
    /// document's outbound link resolves to another **indexed** document, so the
    /// edge is anchored to real, held bytes. Links to documents we do not hold
    /// contribute nothing — there is no content to anchor them to.
    fn trust_scores(&self) -> TrustScores {
        let mut graph = TrustGraph::new();
        for doc in self.docs.values() {
            let targets: Vec<Hash> = doc
                .links
                .iter()
                .filter_map(|link| self.by_url.get(link).and_then(|id| self.docs.get(id)))
                .map(|target| target.content_hash)
                .collect();
            if !targets.is_empty() {
                graph.add_document(doc.content_hash, &targets);
            }
        }
        graph.rank(&TrustConfig::default())
    }

    fn avg_len(&self) -> f32 {
        if self.docs.is_empty() {
            1.0
        } else {
            (self.total_tokens as f32 / self.docs.len() as f32).max(1.0)
        }
    }

    /// Subscribe to a site's feed (idempotent by feed URL).
    pub(crate) fn subscribe_feed(&mut self, sub: FeedSubscription) -> bool {
        self.feeds.subscribe(sub)
    }

    /// All feed subscriptions.
    pub(crate) fn feed_subscriptions(&self) -> &[FeedSubscription] {
        self.feeds.subscriptions()
    }

    /// The active feed-follow policy (politeness caps, item limits).
    pub(crate) fn policy(&self) -> &FollowPolicy {
        self.feeds.policy()
    }

    /// Record the newest item id seen for a feed, so the next poll can stop at
    /// it instead of re-reading the whole feed.
    pub(crate) fn mark_feed_item(&mut self, feed_url: &str, item_id: Option<String>) {
        if let (Some(sub), Some(id)) = (self.feeds.get_mut(feed_url), item_id) {
            sub.last_item_id = Some(id);
        }
    }

    /// Feeds due for a poll at `now_unix`.
    pub(crate) fn due_feeds(&self, now_unix: i64) -> Vec<FeedSubscription> {
        self.feeds.due(now_unix)
    }

    /// Record the outcome of polling a feed.
    pub(crate) fn mark_feed_polled(
        &mut self,
        feed_url: &str,
        now_unix: i64,
        etag: Option<String>,
        last_modified: Option<String>,
    ) {
        if let Some(sub) = self.feeds.get_mut(feed_url) {
            sub.mark_polled(now_unix, etag, last_modified);
        }
    }

    /// Index size snapshot.
    pub(crate) fn stats(&mut self) -> EngineStats {
        let index_root = self.index_root().to_string();
        EngineStats {
            documents: self.docs.len(),
            terms: self.inverted.term_count(),
            postings: self.inverted.posting_count(),
            feeds: self.feeds.len(),
            sites: self.sites.len(),
            index_root,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            cache_entries: self.cache.len(),
        }
    }

    /// Subscribe to whatever feed a freshly crawled page advertises.
    pub(crate) fn auto_subscribe(
        &mut self,
        page_url: &str,
        html: &str,
    ) -> Option<FeedSubscription> {
        let meta = PageMeta::parse(html);
        let feed = meta.primary_feed()?;
        let feed_url = resolve_url(page_url, &feed.href);
        let site = origin_of(page_url);
        let sub = FeedSubscription::new(site, &feed_url, feed.kind);
        self.subscribe_feed(sub.clone());
        Some(sub)
    }
}

/// Resolve a possibly-relative URL against a base page URL.
pub(crate) fn resolve_url(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_owned();
    }
    let origin = origin_of(base);
    if let Some(rest) = href.strip_prefix("//") {
        let scheme = base.split(':').next().unwrap_or("https");
        return format!("{scheme}://{rest}");
    }
    if href.starts_with('/') {
        return format!("{origin}{href}");
    }
    let dir = base.rsplit_once('/').map_or(origin.as_str(), |(d, _)| d);
    format!("{dir}/{href}")
}

/// Resolve a page's outbound `href`s to absolute, de-duplicated http(s) URLs.
///
/// Fragments, empty hrefs, non-http schemes (`mailto:`, `javascript:`), and
/// self-references are dropped: none of them can anchor a content-addressed edge.
pub(crate) fn resolve_links(base: &str, hrefs: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut links = Vec::new();
    for href in hrefs {
        let trimmed = href.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || has_foreign_scheme(trimmed) {
            continue;
        }
        let resolved = resolve_url(base, trimmed);
        // Drop the fragment: `page#section` and `page` are the same document, and
        // a fragment can never anchor a content-addressed edge.
        let resolved = match resolved.split_once('#') {
            Some((head, _)) => head.to_owned(),
            None => resolved,
        };
        if !(resolved.starts_with("http://") || resolved.starts_with("https://")) {
            continue;
        }
        if resolved == base {
            continue;
        }
        if seen.insert(resolved.clone()) {
            links.push(resolved);
        }
    }
    links
}

/// Whether `href` names an absolute scheme other than http(s) (`mailto:`,
/// `javascript:`, `tel:`, …). Such a link cannot resolve to a web page.
fn has_foreign_scheme(href: &str) -> bool {
    let Some(colon) = href.find(':') else {
        return false;
    };
    let scheme = &href[..colon];
    let valid = !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return false;
    }
    !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
}

/// The scheme://host[:port] origin of a URL (empty when unparseable).
pub(crate) fn origin_of(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return String::new();
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    format!("{scheme}://{host}")
}

/// The canonical form of a query's normalized terms, used as the cache key.
///
/// Two raw queries that normalize to the same term sequence share one cache
/// entry, so casing and punctuation differences do not fragment the cache.
fn canonical_query(terms: &[(String, Vec<u32>)]) -> String {
    terms
        .iter()
        .map(|(term, _)| term.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse a feed-kind string from user input.
pub(crate) fn parse_feed_kind(raw: &str) -> FeedKindHint {
    match raw.trim().to_ascii_lowercase().as_str() {
        "atom" => FeedKindHint::Atom,
        "json" => FeedKindHint::Json,
        _ => FeedKindHint::Rss,
    }
}

/// Extract the verifiable optimization signals from a parsed HTML page.
///
/// Everything here is re-derivable from the raw bytes: two clients given the same
/// page compute the same [`SiteSignals`]. The two content-derived signals
/// (`content_tokens`, `dominant_term_ratio`) are left at `0` and filled by
/// [`LocalEngine::store`] once the body has been tokenized.
fn page_signals(meta: &PageMeta, html: &str, url: &str) -> SiteSignals {
    let self_canonical = meta.canonical.as_deref().is_some_and(|href| {
        let origin = origin_of(url);
        let resolved = origin_of(&resolve_url(url, href));
        !origin.is_empty() && resolved == origin
    });
    let open_graph = meta.og.title.is_some()
        || meta.og.description.is_some()
        || meta.og.image.is_some()
        || meta.og.url.is_some()
        || meta.og.og_type.is_some()
        || meta.og.site_name.is_some();
    let twitter_card = meta.twitter.card.is_some()
        || meta.twitter.title.is_some()
        || meta.twitter.description.is_some()
        || meta.twitter.image.is_some();
    let lower = html.to_ascii_lowercase();
    SiteSignals {
        title_len: meta.effective_title().map_or(0, str::len),
        description_len: meta.effective_description().map_or(0, str::len),
        canonical: meta.canonical.is_some(),
        self_canonical,
        viewport: meta.viewport.is_some(),
        lang: meta.lang.is_some(),
        charset: meta.charset.is_some(),
        structured_data: !meta.json_ld.is_empty(),
        open_graph,
        twitter_card,
        hreflang: !meta.hreflang.is_empty(),
        feed: !meta.feeds.is_empty(),
        https: url.starts_with("https://"),
        headings: count_occurrences(&lower, "<h1").saturating_add(count_occurrences(&lower, "<h2")),
        content_tokens: 0,
        outbound_links: count_occurrences(&lower, "href=\"http")
            .saturating_add(count_occurrences(&lower, "href='http")),
        dominant_term_ratio: 0.0,
    }
}

/// Extract the optimization signals a feed item can attest to on its own.
///
/// A feed item carries no page markup, so most hygiene signals are absent; it
/// still earns credit for arriving through a real syndication feed and for the
/// link quality of its title/summary.
fn item_signals(item: &FeedItem, url: &str, from_feed: Option<&str>) -> SiteSignals {
    SiteSignals {
        title_len: item.title.as_deref().map_or(0, str::len),
        description_len: item.summary.as_deref().map_or(0, str::len),
        feed: from_feed.is_some(),
        https: url.starts_with("https://"),
        ..SiteSignals::default()
    }
}

/// Frequency of the most common term relative to the token count (`0..1`). A high
/// value is the signature of keyword stuffing, which [`score_optimization`] demotes.
fn dominant_ratio(terms: &[(String, Vec<u32>)], token_len: u32) -> f32 {
    if token_len == 0 {
        return 0.0;
    }
    let max_tf = terms
        .iter()
        .map(|(_, positions)| positions.len() as u32)
        .max()
        .unwrap_or(0);
    (max_tf as f32 / token_len as f32).clamp(0.0, 1.0)
}

/// Count non-overlapping occurrences of `needle` in an already-lower-cased haystack.
fn count_occurrences(haystack: &str, needle: &str) -> u32 {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0u32;
    let mut rest = haystack;
    while let Some(idx) = rest.find(needle) {
        count = count.saturating_add(1);
        rest = &rest[idx + needle.len()..];
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(title: &str, desc: &str, body: &str) -> String {
        format!(
            "<html><head><title>{title}</title><meta name=\"description\" content=\"{desc}\"></head>\
             <body><h1>{title}</h1><p>{body}</p></body></html>"
        )
    }

    #[test]
    fn indexes_and_ranks_pages() {
        let mut engine = LocalEngine::default();
        engine.index_page(
            "https://a.example/rust",
            &page(
                "Rust programming",
                "systems language",
                "rust rust rust ownership",
            ),
            0,
            None,
        );
        engine.index_page(
            "https://b.example/python",
            &page(
                "Python programming",
                "scripting language",
                "python python dynamic",
            ),
            0,
            None,
        );

        let hits = engine.search("rust", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://a.example/rust");
        assert_eq!(hits[0].title.as_deref(), Some("Rust programming"));

        assert_eq!(engine.stats().documents, 2);
        assert!(engine.stats().terms > 0);
    }

    #[test]
    fn snapshot_round_trip_preserves_the_index() {
        let mut engine = LocalEngine::default();
        engine.index_page(
            "https://a.example/rust",
            &page(
                "Rust programming",
                "systems language",
                "rust rust rust ownership memory",
            ),
            0,
            None,
        );
        engine.index_page(
            "https://b.example/python",
            &page(
                "Python programming",
                "scripting language",
                "python python dynamic typing",
            ),
            0,
            None,
        );
        let hits_before = engine.search("rust", 10);

        let snap = engine.snapshot();
        // The snapshot is JSON-serializable (that is how it leaves the process).
        let json = serde_json::to_string(&snap).expect("snapshot serializes");
        let restored: Snapshot = serde_json::from_str(&json).expect("snapshot deserializes");
        let mut rebuilt = LocalEngine::from_snapshot(&restored);

        // Same documents: the snapshot carried every page back.
        assert_eq!(rebuilt.stats().documents, 2);

        // Same search result: the postings were rebuilt from the stored body.
        let hits_after = rebuilt.search("rust", 10);
        assert_eq!(hits_after.len(), hits_before.len());
        for (a, b) in hits_before.iter().zip(hits_after.iter()) {
            assert_eq!(a.url, b.url);
            assert_eq!(a.title, b.title);
        }

        // Restore is deterministic: the same snapshot always rebuilds the same
        // index. (The live index root is per-instance because document ids are
        // random uuids, so the restored root need not equal the pre-restore
        // root; what must hold is that restoring is reproducible and faithful.)
        let mut rebuilt_again = LocalEngine::from_snapshot(&restored);
        assert_eq!(rebuilt.index_root(), rebuilt_again.index_root());

        // A snapshot with no documents restores to an empty engine.
        let mut empty = LocalEngine::from_snapshot(&Snapshot { docs: Vec::new() });
        assert_eq!(empty.stats().documents, 0);
        assert!(empty.search("rust", 10).is_empty());
    }

    #[test]
    fn skips_noindex_and_respects_reindex() {
        let mut engine = LocalEngine::default();
        let noindex = "<html><head><meta name=\"robots\" content=\"noindex\"></head><body>secret</body></html>";
        assert_eq!(
            engine.index_page("https://x.example", noindex, 0, None),
            IndexOutcome::SkippedRobots
        );

        assert_eq!(
            engine.index_page("https://x.example", &page("T", "d", "hello world"), 0, None),
            IndexOutcome::Indexed
        );
        // Same content → unchanged, no duplicate docs.
        assert_eq!(
            engine.index_page("https://x.example", &page("T", "d", "hello world"), 0, None),
            IndexOutcome::Unchanged
        );
        assert_eq!(engine.stats().documents, 1);

        // New content → replaced, still a single document.
        assert_eq!(
            engine.index_page(
                "https://x.example",
                &page("T", "d", "goodbye world"),
                0,
                None
            ),
            IndexOutcome::Indexed
        );
        assert_eq!(engine.stats().documents, 1);
        assert!(engine.search("hello", 10).is_empty());
        assert_eq!(engine.search("goodbye", 10).len(), 1);
    }

    #[test]
    fn auto_subscribes_to_an_advertised_feed() {
        let mut engine = LocalEngine::default();
        let html = "<html><head><link rel=\"alternate\" type=\"application/rss+xml\" \
                    href=\"/feed.xml\"></head><body>hi</body></html>";
        let sub = engine
            .auto_subscribe("https://blog.example/post", html)
            .unwrap();
        assert_eq!(sub.feed_url, "https://blog.example/feed.xml");
        assert_eq!(sub.site, "https://blog.example");
        assert_eq!(engine.feed_subscriptions().len(), 1);
        assert_eq!(engine.due_feeds(0).len(), 1);
    }

    #[test]
    fn resolves_relative_urls() {
        assert_eq!(
            resolve_url("https://a.example/dir/page", "/feed.xml"),
            "https://a.example/feed.xml"
        );
        assert_eq!(
            resolve_url("https://a.example/dir/page", "feed.xml"),
            "https://a.example/dir/feed.xml"
        );
        assert_eq!(
            resolve_url("https://a.example/", "https://b.example/f"),
            "https://b.example/f"
        );
    }

    #[test]
    fn tracks_site_quality_and_exposes_breakdown() {
        let mut engine = LocalEngine::default();
        let bare = "<html><body><h1>Widget</h1><p>widget alpha beta gamma delta</p></body></html>";
        let rich = "<html lang=\"en\"><head><meta charset=\"utf-8\">\
                    <title>Widgets explained</title>\
                    <meta name=\"description\" content=\"Everything you need to know about \
                    widgets and how they work in practice for real teams.\">\
                    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
                    <link rel=\"canonical\" href=\"https://rich.example/widget\">\
                    <link rel=\"alternate\" type=\"application/rss+xml\" href=\"/feed.xml\">\
                    <script type=\"application/ld+json\">{\"@type\":\"Article\"}</script>\
                    </head><body><h1>Widget</h1><h2>Details</h2>\
                    <p>widget alpha beta gamma delta</p></body></html>";
        assert_eq!(
            engine.index_page("http://bare.example/widget", bare, 0, None),
            IndexOutcome::Indexed
        );
        assert_eq!(
            engine.index_page("https://rich.example/widget", rich, 0, None),
            IndexOutcome::Indexed
        );

        // Two documents, two distinct sites.
        assert_eq!(engine.stats().documents, 2);
        assert_eq!(engine.stats().sites, 2);

        let hits = engine.search("alpha", 10);
        assert_eq!(hits.len(), 2);
        let rich_hit = hits.iter().find(|h| h.url.contains("rich")).unwrap();
        let bare_hit = hits.iter().find(|h| h.url.contains("bare")).unwrap();

        // The engineered page outscores the bare one on the quality axis and its
        // site profile is stronger, while both still match the query.
        assert!(
            rich_hit.quality > bare_hit.quality,
            "rich={} bare={}",
            rich_hit.quality,
            bare_hit.quality
        );
        assert!(rich_hit.site_quality > bare_hit.site_quality);
        assert!(
            rich_hit
                .breakdown
                .iter()
                .any(|c| c.name == "https" && c.value == 1.0)
        );
        assert!(
            bare_hit
                .breakdown
                .iter()
                .any(|c| c.name == "https" && c.value == 0.0)
        );
    }

    #[test]
    fn trust_rewards_pages_with_inbound_links() {
        let mut engine = LocalEngine::default();
        // Two distinct pages match the query. Only one of them is linked to.
        let solo = "<html><head><title>Wireless</title></head><body>\
                    <h1>wireless</h1><p>wireless widget wireless solo</p></body></html>";
        let target = "<html><head><title>Wireless</title></head><body>\
                      <h1>wireless</h1><p>wireless widget wireless target</p></body></html>";
        engine.index_page("https://solo.example/page", solo, 0, None);
        engine.index_page("https://target.example/page", target, 0, None);
        // Two other pages, which do NOT match the query, both link to the target.
        let linker_one = "<html><head><title>Links</title></head><body><h1>links</h1>\
                          <a href=\"https://target.example/page\">go</a> one</body></html>";
        let linker_two = "<html><head><title>Links</title></head><body><h1>links</h1>\
                          <a href=\"https://target.example/page\">go</a> two</body></html>";
        engine.index_page("https://one.example/page", linker_one, 0, None);
        engine.index_page("https://two.example/page", linker_two, 0, None);

        let hits = engine.search("wireless", 10);
        assert_eq!(hits.len(), 2);
        let target = hits
            .iter()
            .find(|h| h.url == "https://target.example/page")
            .unwrap();
        let solo = hits
            .iter()
            .find(|h| h.url == "https://solo.example/page")
            .unwrap();

        // The linked-to page carries all the graph authority; the unlinked one none.
        assert_eq!(target.trust, 1.0);
        assert_eq!(solo.trust, 0.0);
        assert!(target.score > solo.score);
        assert_eq!(hits[0].url, "https://target.example/page");
    }

    #[test]
    fn caches_repeated_queries_until_the_index_changes() {
        let mut engine = LocalEngine::default();
        engine.index_page(
            "https://a.example/rust",
            &page("Rust", "systems", "rust rust ownership"),
            0,
            None,
        );

        let first = engine.search("rust", 10);
        assert_eq!(engine.stats().cache_misses, 1);
        assert_eq!(engine.stats().cache_hits, 0);

        // Same query, unchanged index → the identical answer, from cache.
        let second = engine.search("rust", 10);
        assert_eq!(engine.stats().cache_hits, 1);
        assert_eq!(first.len(), second.len());
        assert_eq!(first[0].url, second[0].url);
        assert_eq!(first[0].content_hash, second[0].content_hash);

        // A different limit is a different key — a miss, never a stale truncation.
        let _ = engine.search("rust", 5);
        assert_eq!(engine.stats().cache_misses, 2);
        assert_eq!(engine.stats().cache_hits, 1);

        // Indexing new content changes the root, retiring every cached answer.
        let root_before = engine.stats().index_root.clone();
        engine.index_page(
            "https://b.example/rust",
            &page("Rust", "systems", "rust crate patterns"),
            0,
            None,
        );
        let root_after = engine.stats().index_root.clone();
        assert_ne!(root_before, root_after);

        let _ = engine.search("rust", 10);
        assert_eq!(engine.stats().cache_misses, 3);
        assert_eq!(engine.stats().cache_hits, 1);
    }

    #[test]
    fn resolves_and_filters_outbound_links() {
        let base = "https://a.example/dir/page";
        let hrefs = vec![
            "https://b.example/x".to_owned(),
            "/local".to_owned(),
            "#frag".to_owned(),
            "mailto:hi@a.example".to_owned(),
            "https://a.example/dir/page".to_owned(),
            "https://b.example/x".to_owned(),
            // A fragment on a path is stripped, not treated as a new page:
            "https://b.example/x#section".to_owned(),
            // …and a self-link with a fragment collapses onto `base`.
            "https://a.example/dir/page#top".to_owned(),
        ];
        assert_eq!(
            resolve_links(base, &hrefs),
            vec![
                "https://b.example/x".to_owned(),
                "https://a.example/local".to_owned()
            ]
        );
    }
}
