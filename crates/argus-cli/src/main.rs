//! `argus` — the operator CLI.
//!
//! Subcommands map to the operations an operator performs against a live node:
//! - `status`  print local config and derived parameters
//! - `query`   run a search against the HTTP API and print the JSON result
//! - `repute`  preview reputation math for a hypothetical hoster
//! - `stake`   preview staking/slashing math for a given amount

use std::time::Duration;

use anyhow::{Context, Result};
use argus_core::REPUTATION_COMMITTEE_SIZE;
use argus_core::config::{BootstrapPhase, NodeConfig};
use argus_econ::{Obol, StakeTable, token::MICRO_PER_OBOL};
use argus_reputation::{NodeStats, ScoreWeights, reputation_score};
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
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Status => status(),
        Command::Query { text, limit, api } => query(&text, limit, &api).await,
        Command::Repute {
            availability,
            retrieval,
            latency_ms,
            faults,
        } => repute(availability, retrieval, latency_ms, faults),
        Command::Stake { obol } => stake(obol),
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

/// Run a query against a live node's HTTP API and print the JSON result.
async fn query(text: &str, limit: usize, api: &str) -> Result<()> {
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
    // Re-emit the node's own JSON so agents get exactly what the API returned.
    let value: serde_json::Value = serde_json::from_str(&body)
        .with_context(|| format!("node returned a non-JSON body: {body}"))?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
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
}
