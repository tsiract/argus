//! `argus` — the operator CLI.
//!
//! Subcommands map to the operations an operator performs against a live node:
//! - `status`  print local config and derived parameters
//! - `doctor`  verify store/index/network wiring end to end
//! - `query`   run a search against the HTTP API and print the JSON result
//! - `repute`  preview reputation math for a hypothetical hoster
//! - `stake`   preview staking/slashing math for a given amount
//! - `hoster`  read a live node's earnings and health (projected vs. settled)

use std::time::Duration;

use anyhow::{Context, Result};
use argus_core::ArgusError;
use argus_core::REPUTATION_COMMITTEE_SIZE;
use argus_core::config::{BootstrapPhase, NodeConfig};
use argus_core::crypto::{Hash, MerkleProof};
use argus_core::ids::{DocId, TermHash};
use argus_econ::genesis::GenesisAllocation;
use argus_econ::{Obol, StakeTable, token::MICRO_PER_OBOL};
use argus_index::{InvertedIndex, Posting, ShardMap};
use argus_net::GenesisSpec;
use argus_query::light::{LightHit, LightOutcome, verify_and_rank};
use argus_reputation::{NodeStats, ScoreWeights, reputation_score};
use argus_storage::{CapacityGuard, ContentStore};
use clap::{Parser, Subcommand};

/// Operator CLI for Argus.
#[derive(Debug, Parser)]
#[command(
    name = "argus",
    version,
    about = "Argus — operator CLI for the all-seeing decentralized search network"
)]
struct Cli {
    /// Subcommand to run.
    #[command(subcommand)]
    command: Command,
}

/// Available operator commands.
#[derive(Debug, Subcommand)]
enum Command {
    /// Print local configuration and derived parameters.
    Status,
    /// Verify storage, index, and network wiring end to end.
    Doctor,
    /// Run a query against a local node's HTTP API.
    Query {
        /// Query text.
        text: String,
        /// Max results.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// API base URL.
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        api: String,
        /// Verify every hit's inclusion proof client-side, then re-rank, before
        /// printing. Turns `argus` into a light client: unverifiable hits are
        /// dropped rather than trusted (see `docs/mobile.md`).
        #[arg(long)]
        verify: bool,
    },
    /// Preview reputation math for a hypothetical hoster.
    Repute {
        /// Availability in `[0,1]`.
        #[arg(long, default_value_t = 0.99)]
        availability: f64,
        /// Retrieval success in `[0,1]`.
        #[arg(long, default_value_t = 0.99)]
        retrieval: f64,
        /// Median latency (ms).
        #[arg(long, default_value_t = 120)]
        latency_ms: u64,
        /// Proven fault count.
        #[arg(long, default_value_t = 0)]
        faults: u32,
    },
    /// Preview stake amounts in OBOL and micro-OBOL.
    Stake {
        /// Whole OBOL to stake.
        obol: i64,
    },
    /// Print the genesis allocation (who holds what at epoch 0).
    Genesis,
    /// Hoster operations, against a live node.
    Hoster {
        /// Hoster subcommand.
        #[command(subcommand)]
        command: HosterCommand,
    },
}

/// Hoster subcommands.
#[derive(Debug, Subcommand)]
enum HosterCommand {
    /// Show the node's earnings (projected vs. settled) and health.
    Status {
        /// API base URL of the node to inspect.
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        api: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Status => status(),
        Command::Doctor => doctor().await,
        Command::Query {
            text,
            limit,
            api,
            verify,
        } => query(&text, limit, &api, verify).await,
        Command::Repute {
            availability,
            retrieval,
            latency_ms,
            faults,
        } => repute(availability, retrieval, latency_ms, faults),
        Command::Stake { obol } => stake(obol),
        Command::Genesis => genesis(),
        Command::Hoster { command } => match command {
            HosterCommand::Status { api } => hoster_status(&api).await,
        },
    }
}

fn status() -> Result<()> {
    let config = NodeConfig::default();
    let json = serde_json::json!({
        "roles": config.roles.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
        "phase": format!("{:?}", config.phase),
        "committee_size": config.effective_committee_size(),
        "target_committee_size": REPUTATION_COMMITTEE_SIZE,
        "storage_capacity_bytes": config.storage_capacity_bytes,
        "data_dir": config.data_dir,
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    Ok(())
}

/// One wiring check and its outcome.
struct Check {
    /// Short, stable check name (e.g. `storage`).
    name: &'static str,
    /// Whether the check passed.
    ok: bool,
    /// Human-readable detail of what was verified.
    detail: String,
}

/// Verify the store, index, and network layers each do their core job end to
/// end. This is a local, dependency-free smoke test: it feeds each layer a
/// minimal round-trip and reports whether the wiring holds. A failed check
/// exits non-zero so a deploy script can gate on it.
async fn doctor() -> Result<()> {
    let checks = vec![check_storage()?, check_index()?, check_network().await?];
    println!("argus doctor — wiring self-check\n");
    for check in &checks {
        let mark = if check.ok { "ok  " } else { "FAIL" };
        println!("  [{mark}] {:<8} {}", check.name, check.detail);
    }
    let failed = checks.iter().filter(|c| !c.ok).count();
    if failed > 0 {
        eprintln!("\n{failed} of {} check(s) failed", checks.len());
        std::process::exit(1);
    }
    println!("\nall {} checks passed", checks.len());
    Ok(())
}

/// Storage: a content-addressed round-trip verifies, and the capacity guard
/// refuses a write past capacity.
fn check_storage() -> Result<Check> {
    let mut store = ContentStore::new();
    let hash = store.put(b"argus doctor");
    let round_trip = store.get(&hash)? == Some(b"argus doctor".as_slice());

    // capacity - reserve = 90, so 90 fits and the next byte does not.
    let mut guard = CapacityGuard::new(100, 10);
    guard.admit(90)?;
    let refuses_when_full = matches!(guard.admit(1), Err(ArgusError::CapacityExceeded { .. }));

    let ok = round_trip && refuses_when_full;
    Ok(Check {
        name: "storage",
        ok,
        detail: format!(
            "CAS round-trip {}, capacity guard {}",
            if round_trip { "verified" } else { "FAILED" },
            if refuses_when_full {
                "refuses past capacity"
            } else {
                "accepted over capacity"
            },
        ),
    })
}

/// Index: postings insert and look up, the term commitment is stable, eviction
/// prunes, and term→shard placement is in range.
fn check_index() -> Result<Check> {
    let mut index = InvertedIndex::new();
    let term = TermHash::of("rust");
    let doc = DocId::new();
    index.insert(
        term,
        Posting {
            doc_id: doc,
            tf: 2,
            positions: vec![0, 3],
        },
    );
    let found = index.lookup(term).len() == 1;
    let root_stable = index.postings_root(term) == index.postings_root(term);
    let evicted = index.remove_doc(&doc) == 1 && index.term_count() == 0;

    let placed = ShardMap::new(16).shard_of("rust").0 < 16;

    let ok = found && root_stable && evicted && placed;
    Ok(Check {
        name: "index",
        ok,
        detail: format!(
            "insert/lookup {}, root {}, eviction {}, placement {}",
            yn(found),
            yn(root_stable),
            yn(evicted),
            yn(placed),
        ),
    })
}

/// Network: the [`PeerNetwork`](argus_net::PeerNetwork) trait round-trips through
/// the real QUIC transport — two in-process nodes handshake, one dials the other,
/// a request is answered, and a broadcast is delivered. Requires `--features
/// libp2p`; without it the check reports the wire as compiled out.
#[cfg(feature = "libp2p")]
async fn check_network() -> Result<Check> {
    use std::time::Duration;

    use argus_net::{GenesisSpec, Libp2pConfig, Libp2pNetwork, PeerNetwork};

    /// The topic the check broadcasts on.
    const TOPIC: &str = "argus/snapshots";

    /// Poll until a node reports a listen address, or give up.
    async fn wait_listen(net: &Libp2pNetwork) -> Option<String> {
        for _ in 0..200 {
            if let Some(addr) = net.listen_addresses().into_iter().next() {
                return Some(addr);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        None
    }

    let network_id = GenesisSpec::local("argus-doctor").network_id;
    let listen = vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()];
    let a = Libp2pNetwork::new(Libp2pConfig {
        network_id,
        identity_seed: [0x11; 32],
        listen: listen.clone(),
        max_peers_per_subnet: 8,
    })
    .await?;
    let b = Libp2pNetwork::new(Libp2pConfig {
        network_id,
        identity_seed: [0x22; 32],
        listen,
        max_peers_per_subnet: 8,
    })
    .await?;

    let dialed = match wait_listen(&b).await {
        Some(addr) => a
            .dial(&format!("{addr}/p2p/{}", b.local_peer_id()))
            .await
            .is_ok(),
        None => false,
    };
    let listed = a.peers().contains(&b.node_id());
    let answered = a.request(b.node_id(), b"ping").await.is_ok();

    b.subscribe(TOPIC).await?;
    a.subscribe(TOPIC).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = a.broadcast(TOPIC, b"commit").await;
    let mut delivered = false;
    for _ in 0..100 {
        if !b.received_broadcasts().is_empty() {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let ok = dialed && listed && answered && delivered;
    Ok(Check {
        name: "network",
        ok,
        detail: format!(
            "quic dial {}, handshake {}, request {}, gossip {}",
            yn(dialed),
            yn(listed),
            yn(answered),
            yn(delivered),
        ),
    })
}

/// Network: the wire is a feature, not a default. Report it as compiled out.
#[cfg(not(feature = "libp2p"))]
async fn check_network() -> Result<Check> {
    Ok(Check {
        name: "network",
        ok: true,
        detail: "wire compiled out — build with `--features libp2p`".to_owned(),
    })
}

/// Render a boolean as a compact pass/fail word.
fn yn(ok: bool) -> &'static str {
    if ok { "ok" } else { "FAILED" }
}

/// Run a query against a live node's HTTP API and print the JSON result.
///
/// Without `--verify` this re-emits the node's own JSON verbatim. With
/// `--verify` it becomes a **light client**: every hit's inclusion proof is
/// checked against the response's `results_root`, unverifiable hits are
/// dropped, and the survivors are re-ranked on the client (see
/// [`argus_query::light`]).
async fn query(text: &str, limit: usize, api: &str, verify: bool) -> Result<()> {
    let url = search_url(api, text, limit);
    let client = reqwest::Client::builder()
        .user_agent(concat!("argus-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()?;
    let response = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("request to {url} failed"))?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        anyhow::bail!("query failed: {status} — {body}");
    }
    let value: serde_json::Value = serde_json::from_str(&body)
        .with_context(|| format!("node returned a non-JSON body: {body}"))?;

    if !verify {
        // Re-emit the node's own JSON so agents get exactly what the API returned.
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }

    let outcome = verify_results(&value)?;
    let results: Vec<serde_json::Value> = outcome
        .hits
        .iter()
        .map(|hit| {
            serde_json::json!({
                "url": hit.url,
                "score": hit.score,
                "content_hash": hit.content_hash.to_string(),
            })
        })
        .collect();
    let report = serde_json::json!({
        "query": text,
        "verified": outcome.hits.len(),
        "rejected": outcome.rejected,
        "results": results,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Verify a `/search` body's inclusion proofs and re-rank client-side.
///
/// Every hit is checked against the response's `results_root`; hits whose proof
/// is missing or fails to open are counted as rejected, not trusted.
fn verify_results(value: &serde_json::Value) -> Result<LightOutcome> {
    let root_hex = value["results_root"]
        .as_str()
        .context("response has no `results_root` (node predates proof-carrying search?)")?;
    let root = Hash::from_hex(root_hex).context("`results_root` is not valid hex")?;
    let hits_json = value["hits"]
        .as_array()
        .context("response has no `hits` array")?;

    let mut hits = Vec::with_capacity(hits_json.len());
    let mut proofs = Vec::with_capacity(hits_json.len());
    for hit in hits_json {
        let url = hit["url"].as_str().context("hit has no `url`")?.to_owned();
        let score = hit["score"].as_f64().context("hit has no `score`")? as f32;
        let content_hash = Hash::from_hex(
            hit["content_hash"]
                .as_str()
                .context("hit has no `content_hash`")?,
        )
        .context("`content_hash` is not valid hex")?;
        hits.push(LightHit {
            url,
            score,
            content_hash,
        });
        proofs.push(parse_proof(&hit["proof"])?);
    }
    Ok(verify_and_rank(root, &hits, &proofs))
}

/// Parse an inclusion-proof JSON object into a [`MerkleProof`].
fn parse_proof(value: &serde_json::Value) -> Result<MerkleProof> {
    let siblings = value["siblings"]
        .as_array()
        .context("proof has no `siblings` array")?
        .iter()
        .map(|sibling| {
            Hash::from_hex(sibling.as_str().context("sibling is not a string")?)
                .context("sibling is not valid hex")
        })
        .collect::<Result<Vec<Hash>>>()?;
    let path = value["path"].as_u64().context("proof has no `path`")?;
    Ok(MerkleProof { siblings, path })
}

/// Build the `/search` request URL for an API base address.
fn search_url(api: &str, text: &str, limit: usize) -> String {
    let base = api.trim_end_matches('/');
    format!("{base}/search?q={}&limit={limit}", urlencode(text))
}

fn repute(availability: f64, retrieval: f64, latency_ms: u64, faults: u32) -> Result<()> {
    let stats = NodeStats {
        availability,
        retrieval_success: retrieval,
        latency_ms,
        proven_faults: faults,
    };
    let score = reputation_score(&stats, 1.0, &ScoreWeights::default());
    println!("reputation score: {score:.4}");
    Ok(())
}

fn stake(obol: i64) -> Result<()> {
    let amount = Obol::from_obol(obol);
    let mut table = StakeTable::new();
    let node = argus_core::ids::NodeId(argus_core::Hash([7u8; 32]));
    table.stake(node, amount)?;
    println!(
        "staked {} ({} micro-OBOL) on {node}",
        amount,
        obol * MICRO_PER_OBOL
    );
    println!("total staked: {}", table.total());
    let _ = BootstrapPhase::Mature; // phase affects reward rates downstream
    Ok(())
}

/// Print the genesis allocation: the bucket table and the genesis block digest.
///
/// The economic half of the network's genesis — who holds OBOL at epoch 0 —
/// published so an operator can see the starting distribution and pin the
/// genesis block hash. The network half (id, seeds, root snapshot) is printed by
/// `argus status`/the genesis record.
fn genesis() -> Result<()> {
    let allocation = GenesisAllocation::standard();
    let network = GenesisSpec::mainnet();
    let buckets: Vec<serde_json::Value> = allocation
        .buckets()
        .iter()
        .map(|(bucket, amount)| {
            serde_json::json!({
                "bucket": bucket.as_str(),
                "share_bps": bucket.share_bps(),
                "amount_obol": amount.whole(),
                "account": bucket.account().to_string(),
            })
        })
        .collect();
    let json = serde_json::json!({
        "network": network.name,
        "network_id": network.network_id.to_string(),
        "genesis_block": allocation.digest().to_string(),
        "total_obol": allocation.total().whole(),
        "buckets": buckets,
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    Ok(())
}

/// Print the running node's hoster earnings and health (its `/rewards` view).
///
/// The numbers are the node's own — projected vs. settled earnings plus the
/// uptime / PoSt pass-rate / slash summary — so an operator can check their
/// standing from a terminal, with no browser. The projection is labelled by the
/// node; this command never restates it as a balance.
async fn hoster_status(api: &str) -> Result<()> {
    let url = rewards_url(api);
    let client = reqwest::Client::builder()
        .user_agent(concat!("argus-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()?;
    let response = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("request to {url} failed"))?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        anyhow::bail!("rewards request failed: {status} — {body}");
    }
    let value: serde_json::Value = serde_json::from_str(&body)
        .with_context(|| format!("node returned a non-JSON body: {body}"))?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

/// Build the `/rewards` request URL for an API base address.
fn rewards_url(api: &str) -> String {
    format!("{}/rewards", api.trim_end_matches('/'))
}

/// Minimal percent-encoding for query values.
fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_search_url_and_encodes_the_query() {
        assert_eq!(
            search_url("http://127.0.0.1:8080", "p2p search", 5),
            "http://127.0.0.1:8080/search?q=p2p+search&limit=5"
        );
        // A trailing slash on the API base is tolerated.
        assert_eq!(
            search_url("https://node.example/", "a&b=c", 20),
            "https://node.example/search?q=a%26b%3Dc&limit=20"
        );
    }

    #[test]
    fn urlencode_escapes_reserved_bytes() {
        assert_eq!(urlencode("spaced out"), "spaced+out");
        assert_eq!(urlencode("50%"), "50%25");
        assert_eq!(urlencode("ok-._~"), "ok-._~");
    }

    #[test]
    fn builds_rewards_url() {
        assert_eq!(
            rewards_url("http://127.0.0.1:8080"),
            "http://127.0.0.1:8080/rewards"
        );
        // A trailing slash on the API base is tolerated.
        assert_eq!(
            rewards_url("https://node.example/"),
            "https://node.example/rewards"
        );
    }

    /// `--verify` accepts a genuinely proved result set (built the same way the
    /// node builds it) and drops nothing.
    #[test]
    fn verifies_proof_carrying_search_results() {
        use argus_core::merkle::MerkleTree;
        use argus_query::light::result_leaf;

        let url = "https://a.example/rust";
        let content = Hash([3u8; 32]);
        let score = 4.25f32;
        let tree = MerkleTree::new(vec![result_leaf(url, content, score)]);
        let proof = tree.proof(0).expect("leaf has a proof");

        let body = serde_json::json!({
            "results_root": tree.root().to_string(),
            "hits": [{
                "url": url,
                "score": score,
                "content_hash": content.to_string(),
                "proof": {
                    "siblings": proof.siblings.iter().map(|h| h.to_string()).collect::<Vec<_>>(),
                    "path": proof.path,
                },
            }],
        });

        let outcome = verify_results(&body).expect("body parses");
        assert_eq!(outcome.rejected, 0);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].url, url);
    }

    #[test]
    fn a_body_without_a_commitment_is_rejected() {
        let body = serde_json::json!({ "hits": [] });
        assert!(verify_results(&body).is_err());
    }
}
