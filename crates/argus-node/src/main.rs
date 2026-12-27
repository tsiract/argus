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

use anyhow::{Context, Result};
use argus_core::config::{BootstrapPhase, NodeConfig, Role};
use argus_storage::{CapacityGuard, ContentStore};
use clap::Parser;
use std::path::{Path, PathBuf};

/// Command-line surface for the node daemon.
///
/// Every option is `Option`-al (and env-backed) so the resolver can tell an
/// *unset* flag from an explicitly-set one: an unset flag leaves whatever the
/// config file (or the defaults) supplied untouched.
#[derive(Debug, Parser)]
#[command(
    name = "argus-node",
    version,
    about = "Argus — the all-seeing decentralized search network"
)]
struct Cli {
    /// Config file (TOML/JSON). Its values are overlaid on the defaults.
    #[arg(long, env = "ARGUS_CONFIG")]
    config: Option<PathBuf>,

    /// Data directory (overrides config and defaults).
    #[arg(long, env = "ARGUS_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Role(s) to run. Repeat or comma-separate.
    #[arg(long, value_delimiter = ',', env = "ARGUS_ROLES")]
    role: Option<Vec<String>>,

    /// Storage capacity in bytes (0 = unlimited).
    #[arg(long, env = "ARGUS_STORAGE_CAPACITY_BYTES")]
    capacity: Option<u64>,

    /// HTTP API bind address for the query role.
    #[arg(long, env = "ARGUS_API_BIND")]
    api_bind: Option<String>,

    /// Network maturity phase.
    #[arg(long, env = "ARGUS_PHASE")]
    phase: Option<String>,

    /// Wire: multiaddrs to listen on, e.g. `/ip4/0.0.0.0/udp/4001/quic-v1`.
    /// Repeatable. Needs a build with `--features libp2p`.
    #[arg(long, env = "ARGUS_LISTEN")]
    listen: Vec<String>,

    /// Wire: peers to dial at boot, e.g. `/ip4/1.2.3.4/udp/4001/quic-v1/p2p/<id>`.
    /// Repeatable; dialed after the genesis seeds. Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_DIAL")]
    dial: Vec<String>,

    /// Bootstrap/seed peers to dial at boot (overrides `seeds` in the config
    /// file). Repeatable or comma-separated. Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_SEEDS", value_delimiter = ',')]
    seeds: Vec<String>,

    /// Path to this node's Ed25519 key file. Loaded if present, generated and
    /// persisted if not, so the node keeps a stable identity across restarts.
    /// Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_KEY_PATH")]
    key_path: Option<PathBuf>,

    /// Network name. `argus-mainnet` selects mainnet; any other name selects a
    /// local network with that identity. Requires `--features libp2p`.
    #[arg(long, env = "ARGUS_NETWORK")]
    network: Option<String>,

    /// Wire identity: a 32-byte Ed25519 seed as 64 hex chars. When omitted the
    /// key file at `--key-path` is used instead (created on first boot), so a
    /// bare run still gets a stable identity.
    #[arg(long, env = "ARGUS_IDENTITY_SEED")]
    identity_seed: Option<String>,

    /// Wire: broadcast this payload (hex) on the snapshot topic after boot —
    /// used by `scripts/devnet.sh` to prove an exchange. Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_ANNOUNCE")]
    announce: Option<String>,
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
    // The `MockNetwork` query demo is a test double: it only runs in a
    // `--features testing` build. Production boots the real wire below.
    #[cfg(feature = "testing")]
    demo_query(config.effective_committee_size()).await?;

    boot_network(&cli, &config).await?;

    // TODO(consensus): start the validator loop if the validator role is set.
    // TODO(host): spawn the request handlers for Query/Challenge/CrawledDoc.
    // TODO(api): if the query role is set, serve the API (see `argus-api`).
    Ok(())
}

/// Exercises the local, dependency-light pipeline end to end: shard placement,
/// peer directory, staking, committee selection, and quorum math. This proves
/// the crates compose and gives operators something observable at boot while the
/// network loop is still being built.
fn demo_pipeline(committee_size: usize) -> Result<()> {
    use argus_consensus::{Committee, QUORUM_FRACTION, Validator};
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
    let consensus = Committee::new(validators, QUORUM_FRACTION);
    tracing::info!(
        providers = directory.providers(shards[0]).len(),
        staked = %stakes.total(),
        selected = committee.len(),
        quorum_stake = consensus.quorum_stake(),
        "pipeline demo ready"
    );
    Ok(())
}

/// Runs the real query lifecycle — scatter → verify — re-rank — over the
/// in-memory [`argus_net::MockNetwork`], including the two adversarial cases the
/// protocol must survive: an invented document (its Merkle proof fails) and a
/// relevance lie (out-voted by hoster corroboration). This makes Phase 04's
/// network loop observable at boot instead of library-only.
///
/// Gated behind the `testing` feature: `MockNetwork` is a test double, so this
/// demo is not part of the production boot path.
#[cfg(feature = "testing")]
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

/// Boot the real network transport.
///
/// With the `libp2p` feature this constructs a [`argus_net::Libp2pNetwork`] on
/// the configured listens, subscribes to the snapshot topic, dials the `--dial`
/// targets, the configured `--seeds`, and the genesis seeds, optionally
/// announces a snapshot commit, then keeps the process alive reporting inbound
/// broadcasts. Without the feature the wire is compiled out and this says so.
#[cfg(feature = "libp2p")]
async fn boot_network(cli: &Cli, config: &NodeConfig) -> Result<()> {
    use std::time::Duration;

    use argus_net::{GenesisSpec, Libp2pConfig, Libp2pNetwork, PeerNetwork};

    /// The gossip topic snapshot commits travel on.
    const SNAPSHOT_TOPIC: &str = "argus/snapshots";

    let genesis = match cli.network.as_deref() {
        None | Some("argus-mainnet") => GenesisSpec::mainnet(),
        Some(name) => GenesisSpec::local(name),
    };
    let identity_seed = resolve_identity_seed(cli, &config.key_path)?;
    let listen = if cli.listen.is_empty() {
        config.listen.clone()
    } else {
        cli.listen.clone()
    };

    let net = Libp2pNetwork::new(Libp2pConfig {
        network_id: genesis.network_id,
        identity_seed,
        listen,
    })
    .await
    .context("constructing the libp2p transport")?;

    tracing::info!(
        network = %genesis.name,
        network_id = %genesis.network_id,
        peer_id = %net.local_peer_id(),
        node_id = %net.node_id(),
        "wire up"
    );

    net.subscribe(SNAPSHOT_TOPIC)
        .await
        .context("subscribing to the snapshot topic")?;

    // Report the dialable listen addresses once the listeners are bound.
    for _ in 0..100 {
        if !net.listen_addresses().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for addr in net.listen_addresses() {
        let dialable = format!("{addr}/p2p/{}", net.local_peer_id());
        tracing::info!(address = %dialable, "wire listening");
    }

    // Dial explicit `--dial` targets (which name a peer id), then the
    // configured and genesis seeds. Seeds may lack a `/p2p/<peerid>` suffix
    // (a hardcoded `/dns4/…` or a DNS-resolved `/dnsaddr/…`), so those go
    // through the best-effort `bootstrap` path and complete their handshake
    // asynchronously once connected.
    let mut targets = cli.dial.clone();
    targets.extend(config.seeds.iter().cloned());
    targets.extend(argus_net::dial_targets(&genesis));
    for target in targets {
        if target.contains("/p2p/") {
            match net.dial(&target).await {
                Ok(peer) => tracing::info!(peer = %peer, %target, "wire dialed"),
                Err(error) => tracing::warn!(%target, %error, "wire dial failed"),
            }
        } else {
            match net.bootstrap(&target).await {
                Ok(()) => tracing::info!(%target, "wire seed dialed"),
                Err(error) => tracing::warn!(%target, %error, "wire seed dial failed"),
            }
        }
    }

    // Announce a snapshot commit if one was supplied (devnet uses this).
    if let Some(encoded) = &cli.announce {
        let payload = hex::decode(encoded.trim()).context("--announce must be hex")?;
        // Let subscription gossip reach the peers we just dialed before
        // publishing, so a fresh 2-node devnet does not race mesh formation.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        net.broadcast(SNAPSHOT_TOPIC, &payload)
            .await
            .context("announcing the snapshot commit")?;
        tracing::info!(bytes = payload.len(), "wire announced");
    }

    tracing::info!("wire running — press Ctrl-C to stop");
    let mut reported = 0;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            () = tokio::time::sleep(Duration::from_millis(250)) => {
                let received = net.received_broadcasts();
                while reported < received.len() {
                    let (topic, data) = &received[reported];
                    tracing::info!(
                        %topic,
                        peer_count = net.peers().len(),
                        payload = %hex::encode(data),
                        "wire received"
                    );
                    reported += 1;
                }
            }
        }
    }
    Ok(())
}

/// Wire disabled: this build has no transport. Say so and move on.
#[cfg(not(feature = "libp2p"))]
async fn boot_network(cli: &Cli, _config: &NodeConfig) -> Result<()> {
    if cli.listen.is_empty() && cli.dial.is_empty() && cli.announce.is_none() {
        tracing::warn!("wire disabled — build with `--features libp2p` to enable the transport");
    } else {
        tracing::warn!("wire flags ignored — build with `--features libp2p` to enable the wire");
    }
    Ok(())
}

/// Resolve the transport identity seed.
///
/// Precedence: an explicit `--identity-seed` (hex) wins; otherwise the node's
/// key file at `key_path` is loaded — created and persisted on first boot — so
/// the identity is **stable across restarts** and peers can re-dial the node.
///
/// # Errors
/// [`anyhow::Error`] if `--identity-seed` is not 64 hex chars, or if the key
/// file cannot be read, written, or parsed.
#[cfg(feature = "libp2p")]
fn resolve_identity_seed(cli: &Cli, key_path: &Path) -> Result<[u8; 32]> {
    if let Some(encoded) = &cli.identity_seed {
        let bytes = hex::decode(encoded.trim()).context("identity seed must be hex")?;
        return bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("identity seed must be exactly 32 bytes"));
    }
    let signer = argus_net::load_or_create_signer(key_path)
        .with_context(|| format!("loading the identity key at {}", key_path.display()))?;
    tracing::info!(key_path = %key_path.display(), "loaded the node identity key");
    Ok(signer.to_seed())
}

/// Resolve the effective configuration by layering, lowest precedence first:
/// built-in defaults → the `--config` file (TOML or JSON, partial allowed) →
/// explicit CLI flags / `ARGUS_*` environment variables. Each layer overrides
/// only the fields it actually sets, so a small file plus a single flag works.
fn build_config(cli: &Cli) -> Result<NodeConfig> {
    let mut config = match &cli.config {
        Some(path) => load_config(path)?,
        None => NodeConfig::default(),
    };

    if let Some(data_dir) = &cli.data_dir {
        config.data_dir.clone_from(data_dir);
    }
    if let Some(roles) = &cli.role {
        config.roles = roles
            .iter()
            .map(|r| parse_role(r))
            .collect::<Result<Vec<_>>>()?;
    }
    if let Some(capacity) = cli.capacity {
        config.storage_capacity_bytes = capacity;
    }
    if let Some(api_bind) = &cli.api_bind {
        config.api_bind = Some(api_bind.clone());
    }
    if let Some(phase) = &cli.phase {
        config.phase = parse_phase(phase)?;
    }
    if !cli.seeds.is_empty() {
        config.seeds.clone_from(&cli.seeds);
    }
    if let Some(key_path) = &cli.key_path {
        config.key_path.clone_from(key_path);
    }
    Ok(config)
}

/// Read a [`NodeConfig`] from a TOML or JSON file.
///
/// The format is chosen by extension (`.json` → JSON, otherwise TOML). A partial
/// document is valid: [`NodeConfig`] fills every omitted field from its
/// [`Default`], which is exactly what lets flags/env overlay it afterwards.
fn load_config(path: &Path) -> Result<NodeConfig> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading config {}", path.display()))?;
    let is_json = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    Ok(if is_json {
        NodeConfig::from_json(&text)?
    } else {
        NodeConfig::from_toml(&text)?
    })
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
