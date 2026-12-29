//! The daemon's own HTTP surface — the query role at `api_bind`.
//!
//! A node configured with `--api-bind <addr>` (or `api_bind` in its config)
//! serves a small, honest HTTP API on that address, so an operator or an AI
//! agent can query a *running node* without a separate binary. Until now
//! `api_bind` was read at boot and never served: the self-hosted search engine
//! lived in the separate `argus-api` binary.
//!
//! # What it serves
//!
//! - `GET /health` — liveness, identity, and the genesis/network this joined.
//! - `GET /search?q=&limit=` — rank a query against the daemon's own index.
//!   Every hit carries a URL, a content hash, and a Merkle proof, and the
//!   whole list is committed to a `results_root` built with the *same* leaf a
//!   light client rebuilds (`result_leaf`). So the answer is verifiable
//!   client-side, exactly like the self-hosted engine.
//! - `GET /stats` — index size and the committed index root.
//! - `GET /metrics` — process counters plus index health, for operators.
//!
//! # Why it shares the wire handlers' index
//!
//! The daemon answers inbound `Query` requests from the same index it serves
//! HTTP from. One index, one answer: a peer asking over the wire and an agent
//! asking over HTTP see the same corpus. `/search` builds a wire-shaped
//! `Query` and runs the same answer path the wire handler uses, then
//! re-commits the returned hits with `result_leaf` so an agent gets a proof
//! per hit with the familiar `results_root` shape.
//!
//! # Scope
//!
//! This is the query role's *reading* surface: a query and its proof. There
//! is no write path here — new content enters a node by signed `CrawledDoc`
//! submissions over the wire (the `CrawledDoc` handler), which is where the
//! index grows.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Result;
use argus_core::PROTOCOL_VERSION;
use argus_core::crypto::{Hash, MerkleProof};
use argus_core::merkle::MerkleTree;
use argus_core::wire::{Query, QueryResponse};
use argus_net::GenesisSpec;
use argus_query::light::result_leaf;
use axum::extract::{Query as AxumQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};

use crate::serving::DaemonResponder;

/// The `/search` cap for a single request, clamped into this range like the
/// self-hosted engine does.
const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 100;
const MIN_LIMIT: usize = 1;

/// A query string for `/search`.
#[derive(Debug, serde::Deserialize)]
struct SearchParams {
    /// The query text.
    q: String,
    /// Maximum results (default [`DEFAULT_LIMIT`], clamped to 1..=100).
    limit: Option<usize>,
}

/// One ranked result as the HTTP API returns it.
///
/// The fields mirror the self-hosted engine's hit, so an agent reading a
/// daemon answer and a self-hosted answer sees the same schema. The proof is
/// over the light-client leaf, so it verifies against `results_root`.
#[derive(Clone, Debug, serde::Serialize)]
struct ApiHit {
    /// Source URL.
    url: String,
    /// Display title.
    title: Option<String>,
    /// Display snippet.
    description: Option<String>,
    /// Final blended score (relevance + trust + site optimization).
    score: f32,
    /// Normalized text-relevance term (`0..1`).
    text_score: f32,
    /// Content-anchored trust term (`0..1`).
    trust: f32,
    /// Effective site-optimization term (`0..1`).
    quality: f32,
    /// The site's mean optimization across its indexed pages (`0..1`).
    site_quality: f32,
    /// Content hash (hex BLAKE3) for provenance.
    content_hash: String,
    /// Merkle proof binding this hit to the response's `results_root`.
    proof: ApiProof,
}

/// A Merkle inclusion proof over hex-encoded sibling hashes.
#[derive(Clone, Debug, serde::Serialize)]
struct ApiProof {
    /// Sibling hashes, bottom-up, each 64-char lowercase hex.
    siblings: Vec<String>,
    /// Left/right path bitmask.
    path: u64,
}

impl ApiHit {
    /// The light-client leaf binding this hit's URL, content hash, and score.
    #[must_use]
    fn leaf(&self) -> Hash {
        let content = Hash::from_hex(&self.content_hash).unwrap_or(Hash([0; 32]));
        result_leaf(&self.url, content, self.score)
    }
}

impl From<MerkleProof> for ApiProof {
    fn from(proof: MerkleProof) -> Self {
        Self {
            siblings: proof.siblings.iter().map(Hash::to_string).collect(),
            path: proof.path,
        }
    }
}

/// `/search` response envelope — the shape the self-hosted engine and the
/// CLI's `--verify` expect: a `results_root` plus one proof per hit.
#[derive(Debug, serde::Serialize)]
struct SearchResponse {
    /// Echoed query.
    query: String,
    /// Protocol version that produced this response.
    protocol_version: u32,
    /// Number of hits returned.
    count: usize,
    /// Server-side time spent ranking, in milliseconds.
    took_ms: u128,
    /// Hex Merkle root committing the returned hits. A client verifies each
    /// hit's `proof` against this before trusting the result set.
    results_root: String,
    /// Ranked results.
    hits: Vec<ApiHit>,
}

/// `/health` response.
#[derive(Debug, serde::Serialize)]
struct HealthResponse {
    /// Always `ok` while the process serves.
    status: &'static str,
    /// The daemon's Argus identity.
    node_id: String,
    /// Protocol version.
    protocol_version: u32,
    /// The genesis this node joined.
    network: String,
    /// Short hex identity of the joined network.
    network_id: String,
}

/// `/stats` response.
#[derive(Debug, serde::Serialize)]
struct StatsResponse {
    /// Indexed documents.
    documents: usize,
    /// Hex Merkle root committing the whole index.
    index_root: String,
    /// Protocol version.
    protocol_version: u32,
}

/// `/metrics` response: process runtime counters plus index health.
#[derive(Debug, serde::Serialize)]
struct MetricsResponse {
    /// Every HTTP request seen since start (before any shedding).
    requests_total: u64,
    /// `/search` requests that reached the handler.
    searches_total: u64,
    /// Seconds since the process started serving.
    uptime_secs: u64,
    /// Indexed documents.
    documents: usize,
    /// Hex Merkle root committing the whole index.
    index_root: String,
    /// Protocol version.
    protocol_version: u32,
    /// The genesis this node joined.
    network: String,
    /// Short hex identity of the joined network.
    network_id: String,
}

/// Shared server state: the daemon's index (the same one the wire handlers
/// read), the network identity, and the runtime counters.
#[derive(Clone)]
struct AppState {
    responder: Arc<DaemonResponder>,
    genesis: Arc<GenesisSpec>,
    metrics: Arc<Metrics>,
}

/// Runtime counters for `/metrics`.
struct Metrics {
    /// Every request seen since start.
    requests_total: Mutex<u64>,
    /// `/search` requests that reached the handler.
    searches_total: Mutex<u64>,
    /// When the server started serving.
    started: Instant,
}

impl Metrics {
    /// New counters with `started` set to now.
    #[must_use]
    fn new() -> Self {
        Self {
            requests_total: Mutex::new(0),
            searches_total: Mutex::new(0),
            started: Instant::now(),
        }
    }

    /// Count a request.
    fn on_request(&self) {
        if let Ok(mut count) = self.requests_total.lock() {
            *count = count.saturating_add(1);
        }
    }

    /// Count a `/search` request that reached the handler.
    fn on_search(&self) {
        if let Ok(mut count) = self.searches_total.lock() {
            *count = count.saturating_add(1);
        }
    }

    /// The current snapshot: requests, searches, and uptime.
    fn snapshot(&self) -> (u64, u64, u64) {
        (
            *self.requests_total.lock().expect("metrics lock"),
            *self.searches_total.lock().expect("metrics lock"),
            self.started.elapsed().as_secs(),
        )
    }
}

/// Build the daemon's HTTP router.
///
/// `responder` is the daemon's own index — the same one the wire handlers
/// answer `Query` requests from — so HTTP and wire agree.
pub fn router(responder: Arc<DaemonResponder>, genesis: Arc<GenesisSpec>) -> Router {
    let state = AppState {
        responder,
        genesis,
        metrics: Arc::new(Metrics::new()),
    };
    Router::new()
        .route("/health", get(health))
        .route("/search", get(search))
        .route("/stats", get(stats))
        .route("/metrics", get(metrics))
        .route("/metrics/prom", get(metrics_prom))
        .with_state(state)
}

/// Bind and serve the HTTP API on `api_bind`.
///
/// # Errors
/// Propagates a bind failure (the address is taken or malformed) so the caller
/// can log it; a failed bind never leaves a half-started node pretending to
/// serve.
#[cfg_attr(not(feature = "libp2p"), allow(dead_code))]
pub async fn serve(
    bind: &str,
    responder: Arc<DaemonResponder>,
    genesis: Arc<GenesisSpec>,
) -> Result<()> {
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "query-role API serving");
    axum::serve(listener, router(responder, genesis)).await?;
    Ok(())
}

/// Liveness probe plus this node's identity.
async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        node_id: state.responder.node_id().to_string(),
        protocol_version: PROTOCOL_VERSION,
        network: state.genesis.name.clone(),
        network_id: state.genesis.network_id.to_string(),
    })
}

/// Rank a query against the daemon's index, with a proof per hit.
async fn search(
    State(state): State<AppState>,
    AxumQuery(params): AxumQuery<SearchParams>,
) -> Response {
    state.metrics.on_request();
    if params.q.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "`q` is required" })),
        )
            .into_response();
    }
    state.metrics.on_search();
    let started = Instant::now();
    let limit = params
        .limit
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(MIN_LIMIT, MAX_LIMIT);

    // Build a wire-shaped query and run the same answer path the wire
    // handler uses, so an HTTP answer is exactly what a peer gets.
    let terms: Vec<String> = params.q.split_whitespace().map(str::to_owned).collect();
    let query = Query {
        terms: terms.clone(),
        limit,
        snapshot: None,
        nonce: 0,
    };
    // One span per search request, so the JSON log lines nest under it and the
    // tree can later be exported as OTel traces without changing the handlers.
    let span = tracing::info_span!("search", terms = ?terms, limit);
    let _span = span.enter();
    let payload = serde_json::to_vec(&query).unwrap_or_default();
    let reply = state.responder.answer_query_for(&payload);
    let Ok(response): std::result::Result<QueryResponse, serde_json::Error> =
        serde_json::from_slice(&reply)
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "the index could not answer the query" })),
        )
            .into_response();
    };

    let hits = build_api_hits(&state.responder, &response);
    let leaves: Vec<Hash> = hits.iter().map(|hit| hit.leaf()).collect();
    let tree = MerkleTree::new(leaves);
    let proofs: Vec<ApiProof> = (0..hits.len())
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

    Json(SearchResponse {
        query: params.q,
        protocol_version: PROTOCOL_VERSION,
        count: hits.len(),
        took_ms: started.elapsed().as_millis(),
        results_root: tree.root().to_string(),
        hits: hits
            .into_iter()
            .zip(proofs)
            .map(|(mut hit, proof)| {
                hit.proof = proof;
                hit
            })
            .collect(),
    })
    .into_response()
}

/// Convert a wire [`QueryResponse`] into the API's hit view, and give each
/// hit its light-client leaf (so the caller can build `results_root` with it).
///
/// The wire response is proof-carrying over its own `postings_root` (one leaf
/// per posting). The HTTP view re-commits *those hits* with `result_leaf` so a
/// light client can check a hit with just its URL, content hash, and score —
/// the shape the self-hosted engine expects. The two roots differ by design:
/// the wire root binds the posting list, the HTTP root binds the returned
/// result set.
fn build_api_hits(responder: &DaemonResponder, response: &QueryResponse) -> Vec<ApiHit> {
    response
        .hits
        .iter()
        .map(|hit| {
            // The wire `Hit` carries a doc id, not a URL. Look the title and
            // URL up in the index so the hit is usable by an agent; the
            // content hash and score come from the wire hit itself.
            let record = responder.index_record(&hit.doc_id);
            let url = record
                .as_ref()
                .map(|record| record.source_url.clone())
                .unwrap_or_default();
            let content = hit.content_hash;
            ApiHit {
                url,
                // The forward record carries no title: only the URL, content
                // hash, and terms. An agent gets the URL; the title is not
                // derivable from what the index stores.
                title: None,
                description: None,
                score: hit.score,
                text_score: 0.0,
                trust: 0.0,
                quality: 0.0,
                site_quality: 0.0,
                content_hash: content.to_string(),
                proof: ApiProof {
                    siblings: Vec::new(),
                    path: 0,
                },
            }
        })
        .collect()
}

/// Local index size and root, for `/stats`.
async fn stats(State(state): State<AppState>) -> Json<StatsResponse> {
    state.metrics.on_request();
    Json(StatsResponse {
        documents: state.responder.index_len(),
        index_root: state.responder.index_root().to_string(),
        protocol_version: PROTOCOL_VERSION,
    })
}

/// Runtime counters and index health, for operators.
async fn metrics(State(state): State<AppState>) -> Json<MetricsResponse> {
    state.metrics.on_request();
    let (requests_total, searches_total, uptime_secs) = state.metrics.snapshot();
    Json(MetricsResponse {
        requests_total,
        searches_total,
        uptime_secs,
        documents: state.responder.index_len(),
        index_root: state.responder.index_root().to_string(),
        protocol_version: PROTOCOL_VERSION,
        network: state.genesis.name.clone(),
        network_id: state.genesis.network_id.to_string(),
    })
}

/// `/metrics/prom` — the same counters in the Prometheus text exposition
/// format (`text/plain; version=0.0.4`), so a Prometheus server can scrape the
/// node directly. The JSON `/metrics` stays for humans; this is the scrape
/// format. Counters are process-local, which is correct: Prometheus scrapes
/// each node and aggregates.
#[derive(Clone)]
struct PromResponse(String);

impl axum::response::IntoResponse for PromResponse {
    fn into_response(self) -> axum::response::Response {
        (
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            )],
            self.0,
        )
            .into_response()
    }
}

/// Build the Prometheus text exposition from the live counters.
fn prom_text(
    requests_total: u64,
    searches_total: u64,
    uptime_secs: u64,
    documents: usize,
) -> String {
    format!(
        "# Argus node metrics (Prometheus text format)\n\
         argus_requests_total {requests_total}\n\
         argus_searches_total {searches_total}\n\
         argus_uptime_seconds {uptime_secs}\n\
         argus_documents {documents}\n"
    )
}

async fn metrics_prom(State(state): State<AppState>) -> PromResponse {
    state.metrics.on_request();
    let (requests_total, searches_total, uptime_secs) = state.metrics.snapshot();
    let body = prom_text(
        requests_total,
        searches_total,
        uptime_secs,
        state.responder.index_len(),
    );
    PromResponse(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::ids::NodeId;
    use argus_crawler::sign_doc;
    use argus_net::WireResponder;
    use argus_net::{Ed25519Signer, WireRequest};
    use argus_query::light::{LightHit, verify_and_rank};
    use axum::Router;
    use tower::ServiceExt;

    fn responder_with(doc_raw: &[u8]) -> DaemonResponder {
        let crawler = Ed25519Signer::from_seed(&[7u8; 32]);
        let doc = sign_doc(doc_raw, "https://example.com/a", 1, Vec::new(), &crawler);
        let responder = DaemonResponder::new(NodeId(Hash([9; 32])));
        let payload = serde_json::to_vec(&doc).expect("doc is serializable");
        let request = WireRequest {
            peer: doc.crawler,
            peer_key: Some(crawler.verifying_key()),
            payload: &payload,
        };
        responder.respond(&request);
        responder
    }

    /// A router for a responder holding one document.
    fn app_with(raw: &[u8]) -> Router {
        router(
            Arc::new(responder_with(raw)),
            Arc::new(GenesisSpec::local("argus-test")),
        )
    }

    /// Issue a GET and return the status plus the parsed JSON body.
    async fn get(app: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let response = app
            .clone()
            .oneshot(
                axum::extract::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        // An error body is JSON too, so the caller can assert on the status
        // even when there is no result object to read.
        let value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    /// Like `get`, but returns the content-type and the raw text body — for
    /// the `/metrics/prom` text exposition.
    async fn get_prom(app: &Router, uri: &str) -> (StatusCode, String, String) {
        let response = app
            .clone()
            .oneshot(
                axum::extract::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            content_type,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    #[tokio::test]
    async fn search_returns_provable_hits() {
        let app = app_with(b"The Rust language is fast");
        let (status, body) = get(&app, "/search?q=rust&limit=10").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["protocol_version"], PROTOCOL_VERSION);
        assert_eq!(body["count"], 1);
        assert_eq!(body["hits"][0]["url"], "https://example.com/a");

        let root = Hash::from_hex(body["results_root"].as_str().expect("a results_root"))
            .expect("hex root");
        let hits_json = body["hits"].as_array().expect("hits is an array");
        let mut light = Vec::new();
        let mut proofs = Vec::new();
        for entry in hits_json {
            let score = entry["score"].as_f64().expect("score") as f32;
            let content = Hash::from_hex(entry["content_hash"].as_str().expect("hash"))
                .expect("hex content hash");
            let url = entry["url"].as_str().expect("a url");
            light.push(LightHit {
                url: url.to_owned(),
                score,
                content_hash: content,
            });
            let proof = entry["proof"].as_object().expect("proof is an object");
            let siblings = proof["siblings"]
                .as_array()
                .expect("siblings")
                .iter()
                .map(|sibling| Hash::from_hex(sibling.as_str().expect("sibling hex")).expect("hex"))
                .collect();
            proofs.push(MerkleProof {
                siblings,
                path: proof["path"].as_u64().expect("path"),
            });
        }

        let outcome = verify_and_rank(root, &light, &proofs);
        assert_eq!(outcome.rejected, 0);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].url, "https://example.com/a");
    }

    #[tokio::test]
    async fn a_missing_query_is_a_bad_request() {
        let app = app_with(b"anything at all");
        let (status, _) = get(&app, "/search").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn health_reports_identity() {
        let app = app_with(b"anything at all");
        let (status, body) = get(&app, "/health").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
        assert_eq!(body["protocol_version"], PROTOCOL_VERSION);
        assert_eq!(body["network"], "argus-test");
    }

    #[tokio::test]
    async fn stats_report_the_index_size() {
        let app = app_with(b"anything at all");
        let (status, body) = get(&app, "/stats").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["documents"], 1);
        assert!(!body["index_root"].as_str().expect("root").is_empty());
    }

    #[tokio::test]
    async fn a_doc_admitted_over_the_wire_is_searchable_and_provable() {
        // Admit a document through the *wire* path, then search it over HTTP
        // and verify the hit's proof against the response root. This is the
        // end-to-end claim: one index, one answer, verifiable by a client.
        let crawler = Ed25519Signer::from_seed(&[7u8; 32]);
        let doc = sign_doc(
            b"Argus proves every answer with a Merkle proof",
            "https://example.com/proving",
            1,
            Vec::new(),
            &crawler,
        );
        let responder = DaemonResponder::new(NodeId(Hash([9; 32])));
        let payload = serde_json::to_vec(&doc).expect("doc is serializable");
        let request = WireRequest {
            peer: doc.crawler,
            peer_key: Some(crawler.verifying_key()),
            payload: &payload,
        };
        assert!(!responder.respond(&request).is_empty());

        let app = router(
            Arc::new(responder),
            Arc::new(GenesisSpec::local("argus-test")),
        );
        let (status, body) = get(&app, "/search?q=merkle&limit=10").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["count"], 1);

        let root = Hash::from_hex(body["results_root"].as_str().expect("root")).expect("hex root");
        let hits = body["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit["url"], "https://example.com/proving");

        let score = hit["score"].as_f64().expect("score") as f32;
        let content =
            Hash::from_hex(hit["content_hash"].as_str().expect("hash")).expect("hex hash");
        let light = vec![LightHit {
            url: hit["url"].as_str().expect("url").to_owned(),
            score,
            content_hash: content,
        }];
        let proof_obj = hit["proof"].as_object().expect("proof object");
        let siblings: Vec<Hash> = proof_obj["siblings"]
            .as_array()
            .expect("siblings")
            .iter()
            .map(|s| Hash::from_hex(s.as_str().expect("hex")).expect("hex"))
            .collect();
        let proof = MerkleProof {
            siblings,
            path: proof_obj["path"].as_u64().expect("path"),
        };

        let outcome = verify_and_rank(root, &light, &[proof]);
        assert_eq!(outcome.rejected, 0);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].url, "https://example.com/proving");
    }

    #[tokio::test]
    async fn metrics_counts_requests() {
        let app = app_with(b"anything at all");
        let (status, body) = get(&app, "/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["requests_total"], 1);
        assert!(body["documents"].as_u64().expect("documents") >= 1);
    }

    #[tokio::test]
    async fn metrics_prom_exposes_the_text_format() {
        let app = app_with(b"anything at all");

        // First scrape: the counters start from zero and the exposition is the
        // Prometheus text format.
        let (status, content_type, body) = get_prom(&app, "/metrics/prom").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            content_type.contains("version=0.0.4"),
            "should be the text exposition format, got {content_type}"
        );
        assert!(body.contains("argus_requests_total 1"), "body:\n{body}");
        assert!(body.contains("argus_searches_total 0"), "body:\n{body}");
        assert!(body.contains("argus_uptime_seconds "), "body:\n{body}");
        assert!(body.contains("argus_documents 1"), "body:\n{body}");

        // A second scrape counts the request too.
        let (_, _, body2) = get_prom(&app, "/metrics/prom").await;
        assert!(
            body2.contains("argus_requests_total 2"),
            "a second scrape should increment, got:\n{body2}"
        );
    }

    #[test]
    fn a_hit_leaf_changes_with_the_content_hash() {
        let base = ApiHit {
            url: "https://a.example".to_owned(),
            title: None,
            description: None,
            score: 1.0,
            text_score: 0.0,
            trust: 0.0,
            quality: 0.0,
            site_quality: 0.0,
            content_hash: Hash([1; 32]).to_string(),
            proof: ApiProof {
                siblings: Vec::new(),
                path: 0,
            },
        };
        let other = ApiHit {
            content_hash: Hash([2; 32]).to_string(),
            ..base.clone()
        };
        assert_ne!(base.leaf(), other.leaf());
    }
}
