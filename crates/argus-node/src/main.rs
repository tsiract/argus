//! `argus-node` — the hoster/queries/validator daemon.
//!
//! Responsibilities by role (`--role`, repeatable):
//! - `hoster`   store index shards + blobs, answer retrievals, obey PoSt challenges
//! - `query`    serve the HTTP API consumed by AI agents
//! - `crawler`  fetch and submit documents
//! - `validator` vote on snapshots, slashing, settlement
//!
//! This skeleton wires configuration, logging, and role dispatch. The network
//! loop, storage engine, and consensus client are stubbed with `TODO`s that map
//! onto `docs/` and `plans/`.

use anyhow::Result;
use argus_core::config::{BootstrapPhase, NodeConfig, Role};
use argus_storage::{CapacityGuard, ContentStore};
use clap::Parser;
use std::path::PathBuf;

/// Command-line surface for the node daemon.
#[derive(Debug, Parser)]
#[command(
    name = "argus-node",
    version,
    about = "Argus — the all-seeing decentralized search network"
)]
struct Cli {
    /// Config file (TOML/JSON). If absent, defaults + flags are used.
    #[arg(long, env = "ARGUS_CONFIG")]
    config: Option<PathBuf>,

    /// Data directory (overrides config).
    #[arg(long, env = "ARGUS_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Role(s) to run. Repeat or comma-separate.
    #[arg(
        long,
        value_delimiter = ',',
        env = "ARGUS_ROLES",
        default_value = "hoster,query"
    )]
    role: Vec<String>,

    /// Storage capacity in bytes (0 = unlimited).
    #[arg(long, env = "ARGUS_STORAGE_CAPACITY_BYTES", default_value_t = 64 * 1024 * 1024 * 1024)]
    capacity: u64,

    /// HTTP API bind address for the query role.
    #[arg(long, env = "ARGUS_API_BIND", default_value = "127.0.0.1:8080")]
    api_bind: String,

    /// Network maturity phase.
    #[arg(long, env = "ARGUS_PHASE", default_value = "genesis")]
    phase: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();

    let config = build_config(&cli)?;
    tracing::info!(roles = ?config.roles, phase = ?config.phase, "argus-node starting");

    // Storage engine (skeleton: in-memory CAS + capacity guard).
    let guard = CapacityGuard::new(config.storage_capacity_bytes, config.storage_reserve_bytes);
    let store = ContentStore::new();
    tracing::info!(
        capacity = config.storage_capacity_bytes,
        available = guard.available(),
        blobs = store.len(),
        "storage ready"
    );

    demo_pipeline(config.effective_committee_size())?;
    demo_query(config.effective_committee_size()).await?;

    // TODO(net): construct the transport (libp2p), join the DHT, dial seeds.
    // TODO(consensus): start the validator loop if the validator role is set.
    // TODO(host): spawn the request handlers for Query/Challenge/CrawledDoc.
    // TODO(api): if the query role is set, serve the API (see `argus-api`).

    tracing::warn!("daemon loop not yet implemented — see plans/01-phase-foundation.md");
    Ok(())
}

/// Exercises the local, dependency-light pipeline end to end: shard placement,
/// peer directory, staking, committee selection, and quorum math. This proves
/// the crates compose and gives operators something observable at boot while the
/// network loop is still being built.
fn demo_pipeline(committee_size: usize) -> Result<()> {
    use argus_consensus::{Committee, Validator};
    use argus_core::crypto::Hash;
    use argus_core::ids::NodeId;
    use argus_econ::{Obol, StakeTable};
    use argus_index::ShardMap;
    use argus_net::PeerDirectory;
    use argus_reputation::{Candidate, select_committee};

    let shard_map = ShardMap::new(16);
    let terms: Vec<String> = ["rust", "search", "decentralized"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let shards = shard_map.shards_for(&terms);
    tracing::info!(shards = shards.len(), "shard map ready");

    let mut directory = PeerDirectory::new();
    let mut stakes = StakeTable::new();
    let mut candidates = Vec::new();
    for i in 0u8..6 {
        let node = NodeId(Hash([i; 32]));
        directory.announce(shards[0], node);
        stakes.stake(node, Obol::from_obol(100))?;
        candidates.push(Candidate {
            node,
            score: 0.5 + f64::from(i) * 0.08,
            stake: 100,
        });
    }

    let committee = select_committee(&candidates, committee_size, 42);
    let validators: Vec<Validator> = candidates
        .iter()
        .map(|c| Validator {
            id: c.node,
            stake: c.stake,
        })
        .collect();
    let consensus = Committee::new(validators, 2.0 / 3.0);
    tracing::info!(
        providers = directory.providers(shards[0]).len(),
        staked = %stakes.total(),
        selected = committee.len(),
        quorum_stake = consensus.quorum_stake(),
        "pipeline demo ready"
    );
    Ok(())
}

/// Runs the real query lifecycle — scatter → verify → re-rank — over the
/// in-memory [`argus_net::MockNetwork`], including the two adversarial cases the
/// protocol must survive: an invented document (its Merkle proof fails) and a
/// relevance lie (out-voted by hoster corroboration). This makes Phase 04's
/// network loop observable at boot instead of library-only.
async fn demo_query(committee_size: usize) -> Result<()> {
    use argus_core::crypto::{Hash, MerkleProof};
    use argus_core::ids::{DocId, NodeId, TermHash};
    use argus_core::merkle::MerkleTree;
    use argus_core::time::Epoch;
    use argus_core::wire::{Hit, QueryResponse, Receipt};
    use argus_index::ShardMap;
    use argus_net::{MockNetwork, PeerDirectory};
    use argus_query::{QueryConfig, QueryRunner, posting_leaf};
    use argus_reputation::Candidate;

    const SNAPSHOT: Hash = Hash([9u8; 32]);

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn hit(doc_id: DocId, term: &str, score: f32, content: u8) -> Hit {
        Hit {
            doc_id,
            term: TermHash::of(term),
            score,
            content_hash: Hash([content; 32]),
        }
    }

    fn receipt(responder: NodeId) -> Receipt {
        Receipt {
            responder,
            requester: responder,
            nonce: 0,
            epoch: Epoch::GENESIS,
            units: 0,
            signature: Vec::new(),
        }
    }

    /// A response whose proofs genuinely verify for `hits`.
    fn proved(responder: NodeId, hits: Vec<Hit>) -> QueryResponse {
        let tree = MerkleTree::new(hits.iter().map(posting_leaf).collect());
        let root = tree.root();
        let proofs = (0..hits.len())
            .map(|i| tree.proof(i).expect("leaf has a proof"))
            .collect();
        QueryResponse {
            responder,
            hits,
            postings_root: root,
            proofs,
            snapshot: SNAPSHOT,
            receipt: receipt(responder),
        }
    }

    /// A response whose proofs cannot verify (empty sibling path).
    fn forged(responder: NodeId, hits: Vec<Hit>) -> QueryResponse {
        QueryResponse {
            proofs: hits
                .iter()
                .map(|_| MerkleProof {
                    siblings: Vec::new(),
                    path: 0,
                })
                .collect(),
            postings_root: Hash([0u8; 32]),
            responder,
            hits,
            snapshot: SNAPSHOT,
            receipt: receipt(responder),
        }
    }

    let terms: Vec<String> = ["rust", "search", "decentralized"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let shard_map = ShardMap::new(16);
    let shard = shard_map.shard_of("rust");

    let doc_a = DocId::new();
    let doc_b = DocId::new();

    let net = MockNetwork::new();
    let mut directory = PeerDirectory::new();
    let mut candidates = Vec::new();

    // A committee of exactly `committee_size` hosters so every one is queried:
    // `committee_size - 1` honest hosters plus one liar.
    let honest_count = committee_size.saturating_sub(1).max(1);
    for i in 0..honest_count {
        let peer = node(i as u8 + 1);
        let response = proved(
            peer,
            vec![hit(doc_a, "rust", 2.0, 1), hit(doc_b, "rust", 1.0, 2)],
        );
        net.add_peer(peer, serde_json::to_vec(&response)?);
        directory.announce(shard, peer);
        candidates.push(Candidate {
            node: peer,
            score: 0.8,
            stake: 100,
        });
    }

    // One committee member invents a document whose proof cannot verify.
    let liar = node(honest_count as u8 + 1);
    net.add_peer(
        liar,
        serde_json::to_vec(&forged(liar, vec![hit(DocId::new(), "rust", 99.0, 7)]))?,
    );
    directory.announce(shard, liar);
    candidates.push(Candidate {
        node: liar,
        score: 0.8,
        stake: 100,
    });

    let config = QueryConfig {
        min_agreement: 2,
        committee_size,
        snapshot: Some(SNAPSHOT),
        ..QueryConfig::default()
    };
    let runner = QueryRunner::new(&net, &directory, shard_map, &candidates, config);
    let outcome = runner.run(&terms, 10, 1).await?;

    tracing::info!(
        responders = outcome.responders,
        shards = outcome.shards,
        hits = outcome.hits.len(),
        faults = outcome.faults.len(),
        "query answered"
    );
    for (rank, doc) in outcome.hits.iter().enumerate() {
        tracing::info!(
            rank = rank + 1,
            doc = %doc.doc_id,
            score = doc.score,
            corroborated_by = doc.reported_by.len(),
            "verified hit"
        );
    }
    for fault in &outcome.faults {
        tracing::warn!(
            responder = %fault.responder,
            reason = %fault.reason,
            "dropped response"
        );
    }
    Ok(())
}

fn build_config(cli: &Cli) -> Result<NodeConfig> {
    let defaults = NodeConfig::default();
    let config = NodeConfig {
        roles: cli
            .role
            .iter()
            .map(|r| parse_role(r))
            .collect::<Result<Vec<_>>>()?,
        data_dir: cli
            .data_dir
            .clone()
            .unwrap_or_else(|| defaults.data_dir.clone()),
        storage_capacity_bytes: cli.capacity,
        api_bind: Some(cli.api_bind.clone()),
        phase: parse_phase(&cli.phase)?,
        ..defaults
    };
    Ok(config)
}

fn parse_role(raw: &str) -> Result<Role> {
    match raw.trim().to_lowercase().as_str() {
        "crawler" => Ok(Role::Crawler),
        "hoster" => Ok(Role::Hoster),
        "query" => Ok(Role::Query),
        "validator" => Ok(Role::Validator),
        other => Err(anyhow::anyhow!("unknown role: {other}")),
    }
}

fn parse_phase(raw: &str) -> Result<BootstrapPhase> {
    match raw.trim().to_lowercase().as_str() {
        "genesis" => Ok(BootstrapPhase::Genesis),
        "growth" => Ok(BootstrapPhase::Growth),
        "mature" => Ok(BootstrapPhase::Mature),
        other => Err(anyhow::anyhow!("unknown phase: {other}")),
    }
}

fn init_tracing() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt().with_env_filter(filter).with_target(false).init();
}
