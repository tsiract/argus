//! `argus-api` — host your **own** search engine, locally.
//!
//! This is the single-node, self-hosted mode. One process, one index, one box —
//! **no consensus, no sharding, and no earning**. It reuses the exact building
//! blocks the network uses, so a query here behaves like a query there:
//!
//! - [`argus_crawler`] parses each page's **Google-signature metadata** (title,
//!   description, robots/googlebot, canonical, Open Graph, Twitter cards,
//!   JSON-LD, feed links) and reduces it to indexable text;
//! - [`argus_crawler::feed`] discovers and **follows each site's RSS/Atom/JSON
//!   feed**, polling conditionally (ETag / Last-Modified) and incrementally;
//! - [`argus_index`] stores the postings; [`argus_query`] scores them — BM25 for
//!   relevance, blended with a **site-optimization** term and a per-result signal
//!   breakdown so the ranking is inspectable.
//!
//! HTTP surface (v1):
//! - `GET  /health`              liveness + protocol version + network identity
//! - `GET  /stats`               index size (documents, terms, postings, sites, feeds)
//! - `GET  /metrics`             runtime counters (requests, rate limits, cache, faults)
//! - `GET  /rewards`             hoster earnings (projected vs. settled) + health
//! - `GET  /search?q=&limit=`    rank a query against the local index
//! - `POST /index`               index a page (raw `html`, or a `url` to fetch)
//! - `POST /crawl`               fetch a URL, follow its links, index the pages
//! - `GET  /feeds`               list per-site feed subscriptions
//! - `POST /feeds`               subscribe to a feed (RSS / Atom / JSON)
//! - `POST /feeds/poll`          poll every due feed and ingest new items
//!
//! Everything under `--web-dir` (default `web/`) is served as the UI, so
//! opening the bind address in a browser gives you a Google-style search page.

mod crawl_gate;
mod engine;
mod metrics;
mod ratelimit;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use argus_core::PROTOCOL_VERSION;
use argus_core::crypto::{Hash, MerkleProof};
use argus_core::merkle::MerkleTree;
use argus_crawler::{FeedItem, FeedSubscription, Frontier, PageMeta, SharedFrontier, parse_feed};
use argus_econ::{HosterHealth, HosterRewards, Rates};
use argus_net::GenesisSpec;
use argus_query::Component;
use argus_query::light::result_leaf;
use axum::extract::{ConnectInfo, Query as AxumQuery, Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use crawl_gate::CrawlGate;
use engine::{IndexOutcome, LocalEngine, Snapshot, origin_of, parse_feed_kind, resolve_links};
use metrics::Metrics;
use ratelimit::{Decision, RateLimiter};
use serde::{Deserialize, Serialize};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

/// The `User-Agent` sent on every outbound fetch, and the token matched against
/// a site's `robots.txt` `User-agent:` groups.
const USER_AGENT: &str = concat!("argus-api/", env!("CARGO_PKG_VERSION"));

/// Hard ceiling on how many link-hops a `/crawl` may follow from its seed.
const MAX_CRAWL_DEPTH: u32 = 3;

/// Hard ceiling on how many pages a single `/crawl` may fetch, seed included.
const MAX_CRAWL_PAGES: usize = 100;

/// CLI for the self-hosted search engine.
#[derive(Debug, Parser)]
#[command(name = "argus-api", version, about = "Argus local search engine")]
struct Cli {
    /// Bind address for the HTTP server.
    #[arg(long, env = "ARGUS_API_BIND", default_value = "127.0.0.1:8080")]
    bind: String,

    /// Directory holding the UI assets (`index.html`, `styles.css`, `app.js`).
    #[arg(long, env = "ARGUS_WEB_DIR", default_value = "web")]
    web_dir: String,

    /// Requests allowed per client per window. `0` disables rate limiting.
    #[arg(long, env = "ARGUS_RATE_LIMIT", default_value_t = 300)]
    rate_limit: u32,

    /// Rate-limit window, in seconds.
    #[arg(long, env = "ARGUS_RATE_WINDOW_SECS", default_value_t = 60)]
    rate_window_secs: u64,

    /// Network (genesis) to join. `argus-mainnet` is the canonical network;
    /// any other value is a throwaway local network. Nodes that pass the same
    /// value share an identity — the basis of the local devnet.
    #[arg(long, env = "ARGUS_NETWORK", default_value = "argus-mainnet")]
    network: String,
}

/// Shared server state: the single local engine, an outbound HTTP client, the
/// per-client rate limiter guarding the whole surface, and the runtime metrics.
#[derive(Clone)]
struct AppState {
    engine: Arc<Mutex<LocalEngine>>,
    http: reqwest::Client,
    limiter: Arc<Mutex<RateLimiter>>,
    metrics: Arc<Metrics>,
    /// Per-host `robots.txt` gate: obeys `Disallow` and `Crawl-delay`.
    robots: Arc<CrawlGate>,
    /// The genesis this node joined; its `network_id` is the shared identity a
    /// devnet asserts.
    genesis: Arc<GenesisSpec>,
}

/// A JSON error body with an HTTP status.
#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn upstream(err: reqwest::Error) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: err.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

/// Query string for `/search`.
#[derive(Debug, Deserialize)]
struct SearchParams {
    /// The query text.
    q: String,
    /// Maximum results (default 10, clamped to 1..=100).
    limit: Option<usize>,
}

/// One named contribution to a result's site-optimization score.
#[derive(Debug, Serialize)]
struct ApiComponent {
    /// Signal name (stable, for display).
    name: &'static str,
    /// Relative weight within the hygiene half.
    weight: f32,
    /// Sub-score in `[0, 1]`.
    value: f32,
}

/// A Merkle inclusion proof for one result, over hex-encoded sibling hashes.
///
/// A light client rebuilds the hit's leaf and checks it against the response's
/// `results_root` with this proof, so a result cannot be altered in transit
/// without the check failing (see [`argus_query::light`]).
#[derive(Debug, Serialize)]
struct ApiProof {
    /// Sibling hashes, bottom-up, each 64-char lowercase hex.
    siblings: Vec<String>,
    /// Left/right path bitmask.
    path: u64,
}

impl From<MerkleProof> for ApiProof {
    fn from(proof: MerkleProof) -> Self {
        Self {
            siblings: proof.siblings.iter().map(Hash::to_string).collect(),
            path: proof.path,
        }
    }
}

/// One ranked result.
#[derive(Debug, Serialize)]
struct ApiHit {
    /// Source URL.
    url: String,
    /// Display title.
    title: Option<String>,
    /// Display snippet.
    description: Option<String>,
    /// Final blended score (text relevance + trust + site optimization).
    score: f32,
    /// Normalized text-relevance term (`0..1`).
    text_score: f32,
    /// Content-anchored trust term (`0..1`) from the link graph.
    trust: f32,
    /// Effective site-optimization term (`0..1`, page blended with its site).
    quality: f32,
    /// The site's mean optimization across its indexed pages (`0..1`).
    site_quality: f32,
    /// Per-signal breakdown of this page's optimization score.
    breakdown: Vec<ApiComponent>,
    /// Content hash (hex BLAKE3) for provenance.
    content_hash: String,
    /// Feed URL this hit arrived through, if any.
    from_feed: Option<String>,
    /// Fetch time (Unix seconds).
    fetched_at_unix: i64,
    /// Merkle proof binding this hit to the response's `results_root`.
    proof: ApiProof,
}

/// `/search` response envelope.
#[derive(Debug, Serialize)]
struct SearchResponse {
    /// Echoed query.
    query: String,
    /// Protocol version that produced this response.
    protocol_version: u32,
    /// Number of hits returned.
    count: usize,
    /// Server-side time spent ranking, in milliseconds.
    took_ms: u128,
    /// Merkle root committing the returned hits (hex). A client verifies each
    /// hit's `proof` against this before trusting the result set.
    results_root: String,
    /// Ranked results.
    hits: Vec<ApiHit>,
}

/// `/stats` response.
#[derive(Debug, Serialize)]
struct StatsResponse {
    /// Indexed documents.
    documents: usize,
    /// Distinct terms.
    terms: usize,
    /// Total postings.
    postings: usize,
    /// Feed subscriptions.
    feeds: usize,
    /// Distinct sites tracked for optimization.
    sites: usize,
    /// Hex Merkle root committing the whole index — the identity cached
    /// responses are pinned to; it changes whenever the index is mutated.
    index_root: String,
    /// Responses served from the response cache since start.
    cache_hits: u64,
    /// Queries ranked from scratch since start.
    cache_misses: u64,
    /// Protocol version.
    protocol_version: u32,
}

/// `/metrics` response: process runtime counters plus index health.
#[derive(Debug, Serialize)]
struct MetricsResponse {
    /// Every HTTP request seen since start (before any shedding).
    requests_total: u64,
    /// Requests shed with `429` by the rate limiter.
    rate_limited_total: u64,
    /// `/search` requests that reached the handler.
    searches_total: u64,
    /// Upstream/target faults observed (a fetch or index failure).
    faults_total: u64,
    /// Seconds since the process started serving.
    uptime_secs: u64,
    /// Responses served from the response cache since start.
    cache_hits: u64,
    /// Queries ranked from scratch since start.
    cache_misses: u64,
    /// Cached responses currently held.
    cache_entries: usize,
    /// Indexed documents.
    documents: usize,
    /// Distinct terms.
    terms: usize,
    /// Total postings.
    postings: usize,
    /// Hex Merkle root committing the whole index.
    index_root: String,
    /// Protocol version.
    protocol_version: u32,
    /// Network (genesis) this node joined.
    network: String,
    /// Short hex identity of the joined network — the value a devnet asserts is
    /// identical across every node.
    network_id: String,
}

/// `/rewards` response: what the hoster has earned and whether it is healthy.
///
/// The self-hosted `argus-api` earns nothing by design — it is a personal
/// indexer, not a network participant — so `projected` and `settled` read as
/// zero and `mode` says why. The projection is always labelled: an estimate
/// that looked like a balance would mislead. On a network hoster these fields
/// carry the metered figures once the settlement loop is live.
#[derive(Debug, Serialize)]
struct RewardsResponse {
    /// Earning mode; `self-hosted` here (no settlement).
    mode: &'static str,
    /// Plain-language note on why the numbers read as they do.
    note: &'static str,
    /// The frozen rate card any projection is priced against.
    rates: Rates,
    /// Projected vs. settled earnings.
    rewards: HosterRewards,
    /// Uptime / PoSt pass-rate / slash health.
    health: HosterHealth,
    /// Protocol version.
    protocol_version: u32,
    /// Network (genesis) this node joined.
    network: String,
    /// Short hex identity of the joined network.
    network_id: String,
}

/// Body for `/index`.
#[derive(Debug, Deserialize)]
struct IndexRequest {
    /// Canonical URL of the document.
    url: String,
    /// Raw HTML to index; when absent the server fetches `url`.
    html: Option<String>,
    /// Subscribe to the feed this page advertises, if any.
    #[serde(default)]
    subscribe_feed: bool,
    /// The feed URL this document arrived through, if applicable.
    from_feed: Option<String>,
}

/// Body for `/crawl`.
#[derive(Debug, Deserialize)]
struct CrawlRequest {
    /// The URL to fetch and index (the seed).
    url: String,
    /// Link-hops to follow from the seed (`0` = the seed only). Defaults to `0`
    /// and is clamped to [`MAX_CRAWL_DEPTH`].
    #[serde(default)]
    depth: Option<u32>,
    /// Maximum pages to fetch, seed included. Defaults to and is clamped to
    /// [`MAX_CRAWL_PAGES`].
    #[serde(default)]
    max_pages: Option<usize>,
    /// Follow only links on the seed's origin (`scheme://host[:port]`).
    /// Defaults to `true`.
    #[serde(default)]
    same_host: Option<bool>,
    /// Worker tasks fetching concurrently. Defaults to `1` (the sequential walk);
    /// the shared frontier deduplicates URLs across workers and guards a shared
    /// depth map, so they never fetch the same page twice.
    #[serde(default)]
    workers: Option<usize>,
}

/// Result of a crawl. `url`/`outcome`/`fetched`/`feed_subscribed` describe the
/// seed; `crawled`/`indexed`/`depth` summarize the whole walk.
#[derive(Debug, Serialize)]
struct IndexResult {
    /// The seed URL.
    url: String,
    /// The seed's outcome: `indexed` | `skipped_robots` | `skipped_empty` |
    /// `unchanged`.
    outcome: &'static str,
    /// Whether the server fetched the seed's HTML itself — `false` for
    /// caller-supplied HTML or a robots block.
    fetched: bool,
    /// Feed the seed advertised and which we subscribed to, if any.
    feed_subscribed: Option<String>,
    /// Pages visited for this crawl (fetched, blocked, or failed), seed
    /// included.
    crawled: usize,
    /// Pages stored or updated in the index (identical re-crawls are not
    /// counted).
    indexed: usize,
    /// Link-hops the crawl was allowed to follow.
    depth: u32,
}

/// Body for `/feeds`.
#[derive(Debug, Deserialize)]
struct FeedRequest {
    /// Site origin; derived from `feed_url` when omitted.
    site: Option<String>,
    /// Absolute feed URL.
    feed_url: String,
    /// `rss` | `atom` | `json` (default `rss`).
    kind: Option<String>,
}

/// A feed subscription view.
#[derive(Debug, Serialize)]
struct FeedView {
    /// Site origin.
    site: String,
    /// Feed URL.
    feed_url: String,
    /// Advertised flavor.
    kind: &'static str,
    /// Last poll time (Unix seconds).
    last_polled_unix: Option<i64>,
    /// Last seen `ETag`.
    etag: Option<String>,
    /// Last seen `Last-Modified`.
    last_modified: Option<String>,
}

/// Per-feed outcome of a poll.
#[derive(Debug, Serialize)]
struct FeedPoll {
    /// Feed URL.
    feed_url: String,
    /// `ok` | `not_modified` | `error`.
    status: &'static str,
    /// Items ingested.
    indexed: usize,
    /// Detail when `status == "error"`.
    note: Option<String>,
}

/// `/feeds/poll` response.
#[derive(Debug, Serialize)]
struct PollReport {
    /// Feeds polled this round.
    polled: usize,
    /// Per-feed outcomes.
    results: Vec<FeedPoll>,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();

    let http = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(20))
        .build()?;

    let limiter = RateLimiter::new(
        cli.rate_limit,
        Duration::from_secs(cli.rate_window_secs),
        Instant::now(),
    );
    if limiter.enabled() {
        tracing::info!(
            per_client = cli.rate_limit,
            window_secs = cli.rate_window_secs,
            "rate limiting enabled"
        );
    } else {
        tracing::warn!("rate limiting disabled (`--rate-limit 0`)");
    }

    let state = AppState {
        engine: Arc::new(Mutex::new(LocalEngine::default())),
        http,
        limiter: Arc::new(Mutex::new(limiter)),
        metrics: Arc::new(Metrics::new()),
        robots: Arc::new(CrawlGate::new()),
        genesis: Arc::new(genesis_for(&cli.network)),
    };
    tracing::info!(
        network = %state.genesis.name,
        network_id = %state.genesis.network_id,
        "joined network"
    );

    let index_html = std::path::Path::new(&cli.web_dir).join("index.html");
    let static_files = ServeDir::new(&cli.web_dir).fallback(ServeFile::new(index_html));

    let app = Router::new()
        .route("/health", get(health))
        .route("/stats", get(stats))
        .route("/snapshot", get(snapshot_snapshot).post(restore_snapshot))
        .route("/metrics", get(metrics))
        .route("/rewards", get(rewards))
        .route("/search", get(search))
        .route("/index", post(index_doc))
        .route("/crawl", post(crawl))
        .route("/feeds", get(list_feeds).post(subscribe_feed))
        .route("/feeds/poll", post(poll_feeds))
        .layer(middleware::from_fn_with_state(state.clone(), rate_limit))
        .layer(TraceLayer::new_for_http())
        .fallback_service(static_files)
        .with_state(state);

    let addr: SocketAddr = cli.bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, web_dir = %cli.web_dir, "argus-api: local search engine ready");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

/// Per-client rate-limit middleware: the request's source address is checked
/// against the shared [`RateLimiter`]; an over-budget client gets `429` with a
/// `Retry-After` header instead of reaching a handler. Every request is counted
/// here too, so `/metrics` sees traffic whether or not it is shed.
///
/// `/health`, `/metrics`, and `/rewards` are exempt: they are the observability
/// surface, and a limiter that blocks an operator's own scrape is self-defeating.
/// They are still counted in `requests_total`.
async fn rate_limit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    state.metrics.on_request();
    let exempt = matches!(request.uri().path(), "/health" | "/metrics" | "/rewards");
    if !exempt {
        let decision = {
            let mut limiter = state.limiter.lock().expect("rate limiter lock poisoned");
            limiter.check(addr.ip(), Instant::now())
        };
        if let Decision::Deny { retry_after } = decision {
            state.metrics.on_rate_limited();
            let secs = retry_after.as_secs().max(1);
            let mut response = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": "rate limit exceeded",
                    "retry_after": secs,
                })),
            )
                .into_response();
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, HeaderValue::from(secs));
            return response;
        }
    }
    next.run(request).await
}

/// Liveness probe.
async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "service": "argus-api",
        "mode": "local",
        "protocol_version": PROTOCOL_VERSION,
        "network": state.genesis.name,
        "network_id": state.genesis.network_id.to_string(),
    }))
}

/// Local index size.
async fn stats(State(state): State<AppState>) -> Json<StatsResponse> {
    let mut engine = state.engine.lock().expect("engine lock poisoned");
    let s = engine.stats();
    Json(StatsResponse {
        documents: s.documents,
        terms: s.terms,
        postings: s.postings,
        feeds: s.feeds,
        sites: s.sites,
        index_root: s.index_root,
        cache_hits: s.cache_hits,
        cache_misses: s.cache_misses,
        protocol_version: PROTOCOL_VERSION,
    })
}

/// Runtime counters and index health, for scrapers and operators.
async fn metrics(State(state): State<AppState>) -> Json<MetricsResponse> {
    let counters = state.metrics.snapshot();
    let mut engine = state.engine.lock().expect("engine lock poisoned");
    let s = engine.stats();
    Json(MetricsResponse {
        requests_total: counters.requests_total,
        rate_limited_total: counters.rate_limited_total,
        searches_total: counters.searches_total,
        faults_total: counters.faults_total,
        uptime_secs: counters.uptime_secs,
        cache_hits: s.cache_hits,
        cache_misses: s.cache_misses,
        cache_entries: s.cache_entries,
        documents: s.documents,
        terms: s.terms,
        postings: s.postings,
        index_root: s.index_root,
        protocol_version: PROTOCOL_VERSION,
        network: state.genesis.name.clone(),
        network_id: state.genesis.network_id.to_string(),
    })
}

/// The hoster's earnings and health, for operators and the hosting story.
///
/// Reuses the shared [`argus_econ::rewards`] view so the HTTP surface and
/// `argus hoster status` (CLI) report identical numbers. Self-hosted mode
/// settles nothing, so earnings read as zero and the note says so on purpose —
/// a projection must never be mistaken for a balance.
async fn rewards(State(state): State<AppState>) -> Json<RewardsResponse> {
    let counters = state.metrics.snapshot();
    Json(RewardsResponse {
        mode: "self-hosted",
        note: "local mode settles no work: earnings are zero by design. The \
               network earning path (PoSt-metered hosting) is priced by the rate \
               card below and becomes live when the serving loop ships.",
        rates: Rates::v1(),
        rewards: HosterRewards::default(),
        health: HosterHealth {
            uptime_secs: counters.uptime_secs,
            ..HosterHealth::default()
        },
        protocol_version: PROTOCOL_VERSION,
        network: state.genesis.name.clone(),
        network_id: state.genesis.network_id.to_string(),
    })
}

/// Rank a query against the local index.
///
/// The returned list is committed to a Merkle root ([`SearchResponse::results_root`])
/// with one inclusion proof per hit, so a light client can verify every result
/// before trusting it (see [`argus_query::light`]).
async fn search(
    State(state): State<AppState>,
    AxumQuery(params): AxumQuery<SearchParams>,
) -> Json<SearchResponse> {
    state.metrics.on_search();
    let started = Instant::now();
    let limit = params.limit.unwrap_or(10).clamp(1, 100);
    let hits = {
        let mut engine = state.engine.lock().expect("engine lock poisoned");
        engine.search(&params.q, limit)
    };
    let (results_root, proofs) = commit_results(&hits);
    let hits = hits
        .into_iter()
        .zip(proofs)
        .map(|(h, proof)| ApiHit {
            url: h.url,
            title: h.title,
            description: h.description,
            score: h.score,
            text_score: h.text_score,
            trust: h.trust,
            quality: h.quality,
            site_quality: h.site_quality,
            breakdown: h.breakdown.into_iter().map(component_view).collect(),
            content_hash: h.content_hash,
            from_feed: h.from_feed,
            fetched_at_unix: h.fetched_at_unix,
            proof,
        })
        .collect::<Vec<_>>();
    Json(SearchResponse {
        query: params.q,
        protocol_version: PROTOCOL_VERSION,
        count: hits.len(),
        took_ms: started.elapsed().as_millis(),
        results_root: results_root.to_string(),
        hits,
    })
}

/// Commit a ranked result list to a Merkle root, with a proof per hit.
///
/// The leaf is [`result_leaf`] — the exact function a light client rebuilds —
/// so the server's commitment and the client's check agree by construction.
fn commit_results(hits: &[engine::LocalHit]) -> (Hash, Vec<ApiProof>) {
    let leaves: Vec<Hash> = hits
        .iter()
        .map(|hit| {
            let content = Hash::from_hex(&hit.content_hash).unwrap_or(Hash([0u8; 32]));
            result_leaf(&hit.url, content, hit.score)
        })
        .collect();
    let tree = MerkleTree::new(leaves);
    let proofs = (0..hits.len())
        .map(|index| {
            tree.proof(index).map_or(
                ApiProof {
                    siblings: Vec::new(),
                    path: 0,
                },
                ApiProof::from,
            )
        })
        .collect();
    (tree.root(), proofs)
}

/// Index a page: from supplied HTML, or by fetching the URL.
async fn index_doc(
    State(state): State<AppState>,
    Json(req): Json<IndexRequest>,
) -> Result<Json<IndexResult>, ApiError> {
    if req.url.trim().is_empty() {
        return Err(ApiError::bad_request("`url` is required"));
    }
    let (html, fetched) = match req.html {
        Some(html) => (html, false),
        None => match polite_fetch(&state, &req.url).await {
            Ok(FetchOutcome::Fetched(html)) => (html, true),
            Ok(FetchOutcome::Blocked) => return Ok(Json(blocked_result(&req.url))),
            Err(err) => {
                state.metrics.on_fault();
                return Err(err);
            }
        },
    };

    let now = now_unix();
    let mut engine = state.engine.lock().expect("engine lock poisoned");
    let outcome = engine.index_page(&req.url, &html, now, req.from_feed);
    let feed_subscribed = if req.subscribe_feed {
        engine.auto_subscribe(&req.url, &html).map(|s| s.feed_url)
    } else {
        None
    };
    Ok(Json(IndexResult {
        url: req.url,
        outcome: outcome.as_str(),
        fetched,
        feed_subscribed,
        crawled: 1,
        indexed: usize::from(outcome == IndexOutcome::Indexed),
        depth: 0,
    }))
}

/// Fetch a URL, index it, and follow its links outward — a bounded, host-scoped
/// breadth-first walk. Feeds advertised by the **seed** are auto-subscribed.
///
/// Each visited page is fetched the polite way ([`polite_fetch`]), indexed, and
/// — unless it already sits at the hop limit — its resolved outbound links are
/// enqueued one hop deeper. The walk stops at `depth` hops, at `max_pages`
/// fetches, or when the frontier drains.
async fn crawl(
    State(state): State<AppState>,
    Json(req): Json<CrawlRequest>,
) -> Result<Json<IndexResult>, ApiError> {
    if req.url.trim().is_empty() {
        return Err(ApiError::bad_request("`url` is required"));
    }
    let depth = req.depth.unwrap_or(0).min(MAX_CRAWL_DEPTH);
    let max_pages = req
        .max_pages
        .unwrap_or(MAX_CRAWL_PAGES)
        .clamp(1, MAX_CRAWL_PAGES);
    let same_host = req.same_host.unwrap_or(true);
    let scope = origin_of(&req.url);

    // The seed's own facts, captured for the response header.
    let (mut seed_outcome, mut seed_fetched, mut seed_feed) =
        (IndexOutcome::SkippedRobots, false, None);

    // A multi-worker walk shares one frontier (dedup) and one depth map, so the
    // workers fetch distinct pages concurrently. One worker keeps the sequential
    // walk, which needs no shared state.
    let workers = req.workers.unwrap_or(1).clamp(1, 16);
    if workers > 1 {
        return Ok(Json(
            crawl_parallel(
                &state, &req.url, depth, max_pages, same_host, scope, workers,
            )
            .await?,
        ));
    }

    let mut frontier = Frontier::new();
    frontier.push(&req.url);
    let mut depth_of: HashMap<String, u32> = HashMap::new();
    depth_of.insert(req.url.clone(), 0);

    let (mut crawled, mut indexed) = (0usize, 0usize);
    while let Some(url) = frontier.pop() {
        if crawled >= max_pages {
            break;
        }
        let url_depth = depth_of.get(&url).copied().unwrap_or(0);
        let is_seed = url == req.url;
        crawled += 1;

        let html = match polite_fetch(&state, &url).await {
            Ok(FetchOutcome::Fetched(html)) => html,
            Ok(FetchOutcome::Blocked) => {
                if is_seed {
                    return Ok(Json(blocked_result(&req.url)));
                }
                continue;
            }
            Err(err) => {
                // A dead link mid-walk is not fatal; only the seed's failure is.
                if is_seed {
                    state.metrics.on_fault();
                    return Err(err);
                }
                continue;
            }
        };

        let now = now_unix();
        let (outcome, feed_subscribed, links) = {
            let mut engine = state.engine.lock().expect("engine lock poisoned");
            let outcome = engine.index_page(&url, &html, now, None);
            let feed_subscribed = if is_seed {
                engine.auto_subscribe(&url, &html).map(|s| s.feed_url)
            } else {
                None
            };
            let links = if url_depth < depth {
                resolve_links(&url, &PageMeta::parse(&html).links)
            } else {
                Vec::new()
            };
            (outcome, feed_subscribed, links)
        };

        if outcome == IndexOutcome::Indexed {
            indexed += 1;
        }
        if is_seed {
            seed_outcome = outcome;
            seed_fetched = true;
            seed_feed = feed_subscribed;
        }

        for link in links {
            if (same_host && origin_of(&link) != scope) || depth_of.contains_key(&link) {
                continue;
            }
            depth_of.insert(link.clone(), url_depth + 1);
            frontier.push(&link);
        }
    }

    Ok(Json(IndexResult {
        url: req.url,
        outcome: seed_outcome.as_str(),
        fetched: seed_fetched,
        feed_subscribed: seed_feed,
        crawled,
        indexed,
        depth,
    }))
}

/// Shared state for a multi-worker walk: one deduping frontier, one depth map,
/// one seed slot, and the counters every worker updates.
struct ParallelCrawl {
    ctx: Arc<CrawlCtx>,
    frontier: SharedFrontier,
    depth_of: Mutex<HashMap<String, u32>>,
    seed: Mutex<SeedFacts>,
    crawled: AtomicUsize,
    indexed: AtomicUsize,
    seed_url: String,
    max_pages: usize,
    max_depth: u32,
    same_host: bool,
    scope: String,
}

/// The pieces of [`AppState`] a worker task needs, cloned into `Arc`s so the
/// tasks can own them.
struct CrawlCtx {
    engine: Arc<Mutex<LocalEngine>>,
    http: reqwest::Client,
    robots: Arc<CrawlGate>,
}

/// The seed's outcome, fetched flag and subscribed feed, shared by the workers.
struct SeedFacts {
    outcome: &'static str,
    fetched: bool,
    feed: Option<String>,
}

impl ParallelCrawl {
    fn new(
        state: &AppState,
        seed_url: &str,
        max_pages: usize,
        max_depth: u32,
        same_host: bool,
        scope: String,
    ) -> Self {
        let ctx = Arc::new(CrawlCtx {
            engine: state.engine.clone(),
            http: state.http.clone(),
            robots: state.robots.clone(),
        });
        let frontier = SharedFrontier::new(Duration::ZERO);
        frontier.push(seed_url);
        Self {
            ctx,
            frontier,
            depth_of: Mutex::new(HashMap::new()),
            seed: Mutex::new(SeedFacts {
                outcome: "skipped_robots",
                fetched: false,
                feed: None,
            }),
            crawled: AtomicUsize::new(0),
            indexed: AtomicUsize::new(0),
            seed_url: seed_url.to_owned(),
            max_pages,
            max_depth,
            same_host,
            scope,
        }
    }

    /// Fetch and index one URL, then enqueue its same-scope links at the next
    /// depth. Each worker loops until the frontier drains or the page cap is hit.
    async fn worker(self: &Arc<Self>) {
        loop {
            if self.crawled.load(Ordering::SeqCst) >= self.max_pages {
                break;
            }
            let Some(url) = self.frontier.pop(Instant::now()) else {
                if self.frontier.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            };
            self.crawled.fetch_add(1, Ordering::SeqCst);

            let depth = self
                .depth_of
                .lock()
                .expect("depth map")
                .get(&url)
                .copied()
                .unwrap_or(0);
            let is_seed = url == self.seed_url;
            let html = match polite_fetch_ctx(&self.ctx, &url).await {
                Ok(FetchOutcome::Fetched(html)) => html,
                Ok(FetchOutcome::Blocked) => {
                    if is_seed {
                        *self.seed.lock().expect("seed") = SeedFacts {
                            outcome: "skipped_robots",
                            fetched: false,
                            feed: None,
                        };
                    }
                    continue;
                }
                Err(_) => {
                    if is_seed {
                        *self.seed.lock().expect("seed") = SeedFacts {
                            outcome: "error",
                            fetched: false,
                            feed: None,
                        };
                    }
                    // A dead link mid-walk is not fatal; only the seed's failure
                    // changes the reported outcome (the sequential walk returns an
                    // error for it, but a parallel walk reports it in the result).
                    continue;
                }
            };

            let now = now_unix();
            let links = if depth < self.max_depth {
                resolve_links(&url, &PageMeta::parse(&html).links)
            } else {
                Vec::new()
            };
            let (outcome, feed) = {
                let mut engine = self.ctx.engine.lock().expect("engine lock poisoned");
                let outcome = engine.index_page(&url, &html, now, None);
                let feed = if is_seed {
                    engine.auto_subscribe(&url, &html).map(|s| s.feed_url)
                } else {
                    None
                };
                (outcome, feed)
            };
            if is_seed {
                *self.seed.lock().expect("seed") = SeedFacts {
                    outcome: outcome.as_str(),
                    fetched: true,
                    feed,
                };
            }
            if outcome == IndexOutcome::Indexed {
                self.indexed.fetch_add(1, Ordering::SeqCst);
            }

            for link in links {
                if self.same_host && origin_of(&link) != self.scope {
                    continue;
                }
                let mut depth_of = self.depth_of.lock().expect("depth map");
                if depth_of.contains_key(&link) {
                    continue;
                }
                depth_of.insert(link.clone(), depth + 1);
                drop(depth_of);
                self.frontier.push(&link);
            }
        }
    }
}

/// Polite fetch for the parallel walk (same rules as [`polite_fetch`]).
async fn polite_fetch_ctx(ctx: &CrawlCtx, url: &str) -> Result<FetchOutcome, ApiError> {
    if !ctx.robots.permit(&ctx.http, url, USER_AGENT).await {
        return Ok(FetchOutcome::Blocked);
    }
    ctx.robots.respect_delay(url, USER_AGENT).await;
    let html = fetch(&ctx.http, url).await?;
    Ok(FetchOutcome::Fetched(html))
}

/// The `/crawl` walk with `workers` concurrent fetchers sharing one frontier and
/// one depth map, so no URL is fetched twice. `workers` must be > 1.
async fn crawl_parallel(
    state: &AppState,
    seed_url: &str,
    max_depth: u32,
    max_pages: usize,
    same_host: bool,
    scope: String,
    workers: usize,
) -> Result<IndexResult, ApiError> {
    let crawl = Arc::new(ParallelCrawl::new(
        state, seed_url, max_pages, max_depth, same_host, scope,
    ));
    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let c = Arc::clone(&crawl);
        handles.push(tokio::spawn(async move { c.worker().await }));
    }
    for h in handles {
        // A worker panic would lose the walk; surface it as an error.
        h.await.expect("crawl worker panicked");
    }
    let seed = crawl.seed.lock().expect("seed");
    Ok(IndexResult {
        url: seed_url.to_owned(),
        outcome: seed.outcome,
        fetched: seed.fetched,
        feed_subscribed: seed.feed.clone(),
        crawled: crawl.crawled.load(Ordering::SeqCst),
        indexed: crawl.indexed.load(Ordering::SeqCst),
        depth: max_depth,
    })
}

/// `GET /snapshot`: export the index as JSON (the documents and the body text
/// needed to rebuild the postings). The feed scheduler and reputation book are
/// live state and are not part of the searchable index.
async fn snapshot_snapshot(State(state): State<AppState>) -> Json<Snapshot> {
    let engine = state.engine.lock().expect("engine lock poisoned");
    Json(engine.snapshot())
}

/// `POST /restore`: replace the engine with one rebuilt from a snapshot, so a
/// node can bootstrap its index without re-crawling. The snapshot is re-indexed
/// from each document's stored body with deterministic ids.
async fn restore_snapshot(
    State(state): State<AppState>,
    Json(snap): Json<Snapshot>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let rebuilt = LocalEngine::from_snapshot(&snap);
    *state.engine.lock().expect("engine lock poisoned") = rebuilt;
    Ok(Json(serde_json::json!({ "restored": snap.len() })))
}

/// List the per-site feed subscriptions.
async fn list_feeds(State(state): State<AppState>) -> Json<Vec<FeedView>> {
    let engine = state.engine.lock().expect("engine lock poisoned");
    let feeds = engine
        .feed_subscriptions()
        .iter()
        .map(|s| FeedView {
            site: s.site.clone(),
            feed_url: s.feed_url.clone(),
            kind: s.kind.as_str(),
            last_polled_unix: s.last_polled_unix,
            etag: s.etag.clone(),
            last_modified: s.last_modified.clone(),
        })
        .collect();
    Json(feeds)
}

/// Subscribe to a site's feed.
async fn subscribe_feed(
    State(state): State<AppState>,
    Json(req): Json<FeedRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if req.feed_url.trim().is_empty() {
        return Err(ApiError::bad_request("`feed_url` is required"));
    }
    let site = req.site.unwrap_or_else(|| origin_of(&req.feed_url));
    let kind = parse_feed_kind(req.kind.as_deref().unwrap_or("rss"));
    let sub = FeedSubscription::new(site, &req.feed_url, kind);
    let added = {
        let mut engine = state.engine.lock().expect("engine lock poisoned");
        engine.subscribe_feed(sub)
    };
    Ok(Json(serde_json::json!({
        "added": added,
        "feed_url": req.feed_url,
    })))
}

/// Poll every feed that is due, then ingest the new items.
async fn poll_feeds(State(state): State<AppState>) -> Result<Json<PollReport>, ApiError> {
    let now = now_unix();
    let (due, policy) = {
        let engine = state.engine.lock().expect("engine lock poisoned");
        (engine.due_feeds(now), *engine.policy())
    };

    let mut results = Vec::with_capacity(due.len());
    for sub in due {
        let mut request = state.http.get(&sub.feed_url);
        for (name, value) in sub.conditional_headers() {
            request = request.header(name, value);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(err) => {
                state.metrics.on_fault();
                results.push(FeedPoll {
                    feed_url: sub.feed_url,
                    status: "error",
                    indexed: 0,
                    note: Some(err.to_string()),
                });
                continue;
            }
        };

        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            let mut engine = state.engine.lock().expect("engine lock poisoned");
            engine.mark_feed_polled(&sub.feed_url, now, None, None);
            results.push(FeedPoll {
                feed_url: sub.feed_url,
                status: "not_modified",
                indexed: 0,
                note: None,
            });
            continue;
        }
        if !response.status().is_success() {
            state.metrics.on_fault();
            results.push(FeedPoll {
                feed_url: sub.feed_url,
                status: "error",
                indexed: 0,
                note: Some(format!("upstream returned {}", response.status())),
            });
            continue;
        }

        let etag = header_string(&response, "etag");
        let last_modified = header_string(&response, "last-modified");
        let bytes = response.bytes().await.map_err(ApiError::upstream)?;

        let feed = match parse_feed(&bytes) {
            Ok(feed) => feed,
            Err(err) => {
                state.metrics.on_fault();
                results.push(FeedPoll {
                    feed_url: sub.feed_url,
                    status: "error",
                    indexed: 0,
                    note: Some(err.to_string()),
                });
                continue;
            }
        };

        let newest = feed.items.first().and_then(|i| i.id.clone());
        let items: Vec<FeedItem> = feed
            .items
            .iter()
            .take(policy.max_items_per_poll)
            .cloned()
            .collect();

        let mut indexed = 0usize;
        for item in &items {
            // Always keep the feed's own summary; it survives a failed page fetch.
            {
                let mut engine = state.engine.lock().expect("engine lock poisoned");
                engine.index_item(item, now, Some(sub.feed_url.clone()));
            }
            indexed += 1;

            if policy.fetch_item_pages {
                if let Some(link) = item.link.clone() {
                    if let Ok(FetchOutcome::Fetched(html)) = polite_fetch(&state, &link).await {
                        let mut engine = state.engine.lock().expect("engine lock poisoned");
                        engine.index_page(&link, &html, now, Some(sub.feed_url.clone()));
                    }
                }
            }
        }

        let mut engine = state.engine.lock().expect("engine lock poisoned");
        engine.mark_feed_polled(&sub.feed_url, now, etag, last_modified);
        engine.mark_feed_item(&sub.feed_url, newest);
        drop(engine);

        results.push(FeedPoll {
            feed_url: sub.feed_url,
            status: "ok",
            indexed,
            note: None,
        });
    }

    Ok(Json(PollReport {
        polled: results.len(),
        results,
    }))
}

/// The outcome of a politeness-checked fetch.
enum FetchOutcome {
    /// The body was retrieved.
    Fetched(String),
    /// The host's `robots.txt` forbids fetching this URL.
    Blocked,
}

/// Fetch a URL the polite way: refuse it if `robots.txt` disallows it, wait out
/// any `Crawl-delay` the host asked for, then fetch it.
async fn polite_fetch(state: &AppState, url: &str) -> Result<FetchOutcome, ApiError> {
    if !state.robots.permit(&state.http, url, USER_AGENT).await {
        return Ok(FetchOutcome::Blocked);
    }
    state.robots.respect_delay(url, USER_AGENT).await;
    let html = fetch(&state.http, url).await?;
    Ok(FetchOutcome::Fetched(html))
}

/// The `/index` and `/crawl` result for a URL a site's `robots.txt` forbade.
fn blocked_result(url: &str) -> IndexResult {
    IndexResult {
        url: url.to_owned(),
        outcome: "skipped_robots",
        fetched: false,
        feed_subscribed: None,
        crawled: 1,
        indexed: 0,
        depth: 0,
    }
}

/// Fetch a URL as text, retrying `429`/`503` a bounded number of times and
/// honoring `Retry-After`, then mapping failures to [`ApiError`].
async fn fetch(http: &reqwest::Client, url: &str) -> Result<String, ApiError> {
    /// How many extra attempts a retryable status earns.
    const MAX_RETRIES: u32 = 2;
    /// Ceiling on any single backoff wait.
    const MAX_WAIT: Duration = Duration::from_secs(10);

    let mut attempt = 0u32;
    loop {
        let response = http.get(url).send().await.map_err(ApiError::upstream)?;
        let status = response.status();
        if status.is_success() {
            return response.text().await.map_err(ApiError::upstream);
        }
        let retryable = matches!(
            status,
            reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE
        );
        if !retryable || attempt >= MAX_RETRIES {
            return Err(ApiError {
                status: StatusCode::BAD_GATEWAY,
                message: format!("upstream returned {status} for {url}"),
            });
        }
        // Honor the server's `Retry-After`, else back off exponentially.
        let wait =
            retry_after(&response).unwrap_or_else(|| Duration::from_millis(500 * (1 << attempt)));
        tokio::time::sleep(wait.min(MAX_WAIT)).await;
        attempt += 1;
    }
}

/// The integer-seconds `Retry-After` a response asks for, if any (the HTTP-date
/// form is ignored, falling back to the backoff).
fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

/// Project a ranking component into its API view.
fn component_view(component: Component) -> ApiComponent {
    ApiComponent {
        name: component.name,
        weight: component.weight,
        value: component.value,
    }
}

/// A response header as an owned string, when present and valid UTF-8.
fn header_string(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)?
        .to_str()
        .ok()
        .map(str::to_owned)
}

/// Current Unix time in seconds.
fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Resolve the genesis a node joins from its `--network` name.
///
/// The reserved name `argus-mainnet` yields the canonical [`GenesisSpec::mainnet`];
/// any other name yields a throwaway [`GenesisSpec::local`] whose identity is
/// derived from the name. Two nodes therefore share a network — the devnet's
/// "shared genesis" — exactly when they are given the same name.
fn genesis_for(network: &str) -> GenesisSpec {
    let mainnet = GenesisSpec::mainnet();
    if network == mainnet.name {
        mainnet
    } else {
        GenesisSpec::local(network)
    }
}

fn init_tracing() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt().with_env_filter(filter).with_target(false).init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_query::light::{LightHit, verify_and_rank};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn page(title: &str, body: &str) -> String {
        format!(
            "<html><head><title>{title}</title></head><body><h1>{title}</h1><p>{body}</p></body></html>"
        )
    }

    /// The `/search` commitment must be verifiable by a light client: the same
    /// `result_leaf` and a proof that opens against `results_root`.
    #[test]
    fn search_results_are_provable_by_a_light_client() {
        let mut engine = LocalEngine::default();
        engine.index_page(
            "https://a.example/rust",
            &page("Rust", "rust rust ownership memory"),
            0,
            None,
        );
        engine.index_page(
            "https://b.example/python",
            &page("Python", "python python dynamic typing"),
            0,
            None,
        );

        let hits = engine.search("rust", 10);
        assert_eq!(hits.len(), 1);
        let (root, proofs) = commit_results(&hits);

        // Rebuild the client's view from the wire form (hex → hash).
        let light: Vec<LightHit> = hits
            .iter()
            .map(|h| LightHit {
                url: h.url.clone(),
                score: h.score,
                content_hash: Hash::from_hex(&h.content_hash).expect("hex hash"),
            })
            .collect();
        let merkle: Vec<MerkleProof> = proofs
            .iter()
            .map(|p| MerkleProof {
                siblings: p
                    .siblings
                    .iter()
                    .map(|s| Hash::from_hex(s).expect("hex sibling"))
                    .collect(),
                path: p.path,
            })
            .collect();

        let outcome = verify_and_rank(root, &light, &merkle);
        assert_eq!(outcome.rejected, 0);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].url, "https://a.example/rust");

        // A tampered score no longer opens against the committed root.
        let mut forged = light.clone();
        forged[0].score = 99.0;
        assert_eq!(verify_and_rank(root, &forged, &merkle).rejected, 1);
    }

    /// The `/rewards` view carries the frozen rate card and reads as healthy,
    /// while being explicit that self-hosted mode settles nothing.
    #[tokio::test]
    async fn rewards_reports_the_rate_card_and_zero_settlement_for_self_hosting() {
        let state = AppState {
            engine: Arc::new(Mutex::new(LocalEngine::default())),
            http: reqwest::Client::new(),
            limiter: Arc::new(Mutex::new(RateLimiter::new(
                0,
                Duration::from_secs(60),
                Instant::now(),
            ))),
            metrics: Arc::new(Metrics::new()),
            robots: Arc::new(CrawlGate::new()),
            genesis: Arc::new(GenesisSpec::local("argus-test")),
        };

        let Json(report) = rewards(State(state)).await;
        assert_eq!(report.mode, "self-hosted");
        assert_eq!(report.rates.storage_per_byte, Rates::v1().storage_per_byte);
        assert_eq!(report.rewards.settled_total(), argus_econ::Obol::ZERO);
        assert_eq!(report.rewards.projected_total(), argus_econ::Obol::ZERO);
        assert!(report.health.is_healthy());
        assert_eq!(report.network, "argus-test");
    }

    /// A tiny static site for crawl tests: serves a few linked pages and counts
    /// every request per path, so a test can assert no URL was fetched twice.
    struct MockSite {
        base: String,
        requests: Arc<Mutex<HashMap<String, usize>>>,
        server: tokio::task::JoinHandle<()>,
    }

    impl MockSite {
        async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind mock");
            let base = format!("http://{}", listener.local_addr().expect("local addr"));
            let requests: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
            let requests_for_loop = Arc::clone(&requests);
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let requests = Arc::clone(&requests_for_loop);
                    tokio::spawn(async move {
                        // Read the request line (enough to learn the path).
                        let mut buf = [0u8; 1024];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .split('?')
                            .next()
                            .unwrap_or("/")
                            .to_owned();
                        *requests
                            .lock()
                            .expect("requests")
                            .entry(path.clone())
                            .or_insert(0) += 1;
                        let (status, ctype, body): (&str, &str, String) = match path.as_str() {
                            "/robots.txt" => ("200 OK", "text/plain", String::new()),
                            "/" => (
                                "200 OK",
                                "text/html",
                                page("Home", "home").replace(
                                    "</body>",
                                    "<a href=\"/a\">a</a><a href=\"/b\">b</a><a href=\"/c\">c</a></body>",
                                ),
                            ),
                            "/a" => (
                                "200 OK",
                                "text/html",
                                page("A", "alpha").replace(
                                    "</body>",
                                    "<a href=\"/d\">d</a></body>",
                                ),
                            ),
                            "/b" => ("200 OK", "text/html", page("B", "bravo")),
                            "/c" => ("200 OK", "text/html", page("C", "charlie")),
                            "/d" => ("200 OK", "text/html", page("D", "delta")),
                            _ => ("404 Not Found", "text/plain", "nope".to_owned()),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.flush().await;
                    });
                }
            });
            Self {
                base,
                requests,
                server,
            }
        }
    }

    /// The parallel `/crawl` walk shares one frontier and one depth map, so with
    /// several workers every page is fetched exactly once and all get indexed.
    #[tokio::test]
    async fn snapshot_then_restore_keeps_the_index_searchable() {
        let state = AppState {
            engine: Arc::new(Mutex::new(LocalEngine::default())),
            http: reqwest::Client::new(),
            limiter: Arc::new(Mutex::new(RateLimiter::new(
                0,
                Duration::from_secs(60),
                Instant::now(),
            ))),
            metrics: Arc::new(Metrics::new()),
            robots: Arc::new(CrawlGate::new()),
            genesis: Arc::new(GenesisSpec::local("argus-test")),
        };
        {
            let mut engine = state.engine.lock().expect("engine");
            engine.index_page(
                "https://a.example/rust",
                &page("Rust", "rust rust ownership memory"),
                0,
                None,
            );
            engine.index_page(
                "https://b.example/python",
                &page("Python", "python dynamic typing"),
                0,
                None,
            );
        }

        // Export, then wipe the engine and restore from the export.
        let Json(snap) = snapshot_snapshot(State(state.clone())).await;
        assert_eq!(snap.len(), 2);
        *state.engine.lock().expect("engine") = LocalEngine::default();

        let Json(restored) = restore_snapshot(State(state.clone()), Json(snap))
            .await
            .expect("restore");
        assert_eq!(restored["restored"], 2);

        // The restored index answers the same query.
        let hits = {
            let mut engine = state.engine.lock().expect("engine");
            engine.search("rust", 10)
        };
        assert_eq!(hits.len(), 1, "restored search: {hits:?}");
        assert_eq!(hits[0].url, "https://a.example/rust");
    }

    #[tokio::test]
    async fn parallel_crawl_fetches_each_page_once_across_workers() {
        let site = MockSite::start().await;
        let state = AppState {
            engine: Arc::new(Mutex::new(LocalEngine::default())),
            http: reqwest::Client::new(),
            limiter: Arc::new(Mutex::new(RateLimiter::new(
                0,
                Duration::from_secs(60),
                Instant::now(),
            ))),
            metrics: Arc::new(Metrics::new()),
            robots: Arc::new(CrawlGate::new()),
            genesis: Arc::new(GenesisSpec::local("argus-test")),
        };

        let seed = format!("{}/", site.base);
        let result = crawl_parallel(
            &state,
            &seed,
            2,    // max depth
            50,   // max pages
            true, // same host
            origin_of(&seed),
            4, // workers
        )
        .await
        .expect("parallel crawl");

        // Five distinct pages (/, /a, /b, /c, /d) were crawled and indexed.
        assert_eq!(result.crawled, 5, "crawled {}", result.crawled);
        assert_eq!(result.indexed, 5, "indexed {}", result.indexed);
        assert_eq!(result.outcome, "indexed");
        assert!(result.fetched);

        // The decisive assertion: each path was requested exactly once, even
        // though four workers fetched concurrently.
        let requests = site.requests.lock().expect("requests");
        for path in ["/", "/a", "/b", "/c", "/d"] {
            assert_eq!(
                requests.get(path).copied().unwrap_or(0),
                1,
                "{path} was fetched more than once under concurrency"
            );
        }
        // Detach the accept loop; the test runtime ends with it.
        drop(site.server);
    }
}
