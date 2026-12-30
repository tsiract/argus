//! `argus-node` — the hoster/queries/validator daemon.
//!
//! Responsibilities by role (`--role`, repeatable):
//! - `hoster`   store index shards + blobs, answer retrievals, obey PoSt challenges
//! - `query`    serve the HTTP API at `api_bind`, proof-carrying `/search`
//!   plus `/health`, `/stats`, `/metrics`
//! - `crawler`  fetch and submit documents
//! - `validator` vote on snapshots, slashing, settlement
//!
//! This skeleton wires configuration, logging, and role dispatch. The network
//! loop, storage engine, and consensus client are stubbed with `TODO`s that map
//! onto `docs/` and `plans/`.

use anyhow::{Context, Result, bail};
use argus_core::config::{BootstrapPhase, NodeConfig, ResourceLimits, Role};
use argus_storage::{CapacityGuard, ContentStore};
use clap::{Args, Parser, Subcommand};
use std::path::{Path, PathBuf};
#[cfg(feature = "libp2p")]
use std::sync::Arc;
use std::time::Duration;

// The validator loop is driven from the wire (`boot_network`, `libp2p`) and
// exercised directly by its own unit tests, so it is only compiled for those
// two builds — a plain build has neither a network nor the tests to use it.
#[cfg(any(feature = "libp2p", test))]
mod validator;

// The daemon's own HTTP query-role surface (`api.rs`): `/health`, `/search`,
// `/stats`, `/metrics`, served at `api_bind` when the query role is set.
// `/search` runs the same answer path the wire handlers use.
#[cfg(any(feature = "libp2p", test))]
mod api;

// The daemon's per-request wire handlers (`serving.rs`): `CrawledDoc`
// requests (verify the peer's signature with its recovered public key, then
// admit into the index), `Query` requests (answer from the index with
// proof-carrying hits), and `Challenge` requests (open the challenged shard
// leaves to prove storage).
#[cfg(any(feature = "libp2p", test))]
mod consensus_serve;
mod serving;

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
    /// Optional subcommand. When absent the daemon runs a single node from the
    /// flags/config below.
    #[command(subcommand)]
    command: Option<Command>,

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

    /// Runtime worker threads for this instance (0 = all available cores).
    #[arg(long, env = "ARGUS_CPU_THREADS")]
    cpu_threads: Option<usize>,

    /// Ceiling on concurrently-served requests (0 = unlimited).
    #[arg(long, env = "ARGUS_MAX_CONCURRENT_REQUESTS")]
    max_concurrent_requests: Option<usize>,

    /// Enable GPU assistance (a toggle only — no GPU compute ships yet).
    #[arg(long, env = "ARGUS_GPU")]
    gpu: bool,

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

    /// One-shot requester mode: dial `--dial` peers, send each a `Query` with
    /// `--ask-terms`, and verify the answer's inclusion proofs. Prints the hit
    /// count and exits non-zero if a proof fails or a peer is unreachable.
    /// Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_ASK_QUERY")]
    ask_query: Option<String>,

    /// Comma-separated search terms for `--ask-query`.
    #[arg(long, env = "ARGUS_ASK_TERMS")]
    ask_terms: Option<String>,

    /// One-shot requester mode: dial `--dial` peers, send each a `Challenge`
    /// for `--ask-shard` on `--ask-leaves`, and verify the openings against the
    /// shard root the peer returns. Prints the result and exits non-zero on
    /// failure. Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_ASK_CHALLENGE")]
    ask_challenge: Option<String>,

    /// The shard id (decimal) for `--ask-challenge`.
    #[arg(long, env = "ARGUS_ASK_SHARD")]
    ask_shard: Option<u16>,

    /// Comma-separated leaf indexes for `--ask-challenge`.
    #[arg(long, env = "ARGUS_ASK_LEAVES")]
    ask_leaves: Option<String>,

    /// Server mode: hold a shard of this id with deterministic leaves (one
    /// per index, 0..256) so a peer can challenge it. Needs `--features
    /// libp2p`.
    #[arg(long, env = "ARGUS_HOLD_SHARD")]
    hold_shard: Option<u16>,

    /// Requester mode: submit a signed CrawledDoc for `--submit-url` with
    /// `--submit-content` to each dialed peer, so they index it. Then
    /// `--ask-query` can hit it. Needs `--features libp2p`.
    #[arg(long, env = "ARGUS_SUBMIT_URL")]
    submit_url: Option<String>,

    /// The page content for `--submit-url`.
    #[arg(long, env = "ARGUS_SUBMIT_CONTENT")]
    submit_content: Option<String>,

    /// Validator mode: a shard commitment to challenge, as
    /// `hoster_node_id:shard:root_hex:leaves:bytes` (repeatable). The validator
    /// sweeps these each epoch and slashes a hoster whose PoSt fails. This is
    /// the live wiring that was a `TODO(host)` — without it the node settles
    /// clean with no placements.
    #[arg(long, env = "ARGUS_COMMITMENT")]
    commitment: Vec<String>,

    /// Print this node's full 64-hex node id and exit. Used by devnet scripts
    /// to learn a peer's id for a `--commitment`.
    #[arg(long, env = "ARGUS_PRINT_NODE_ID")]
    print_node_id: bool,
}

/// Optional subcommands. Absent → run one node from the flags above.
#[derive(Debug, Subcommand)]
enum Command {
    /// Run N node instances on one machine — one child `argus-node --config
    /// <file>` per config file in a directory — and report each one's health.
    ///
    /// Each instance reads its own config, so it gets its own `data_dir`,
    /// `listen`, `api_bind`, `key_path`, capacity, and `resources` caps; the
    /// supervisor just launches and watches them.
    Supervise(SuperviseArgs),
}

/// Arguments for the `supervise` subcommand.
#[derive(Debug, Args)]
struct SuperviseArgs {
    /// Directory holding one config file (`*.toml` / `*.json`) per instance.
    #[arg(long, env = "ARGUS_CONFIG_DIR")]
    config_dir: PathBuf,

    /// Restart an instance that exits unexpectedly.
    #[arg(long, env = "ARGUS_SUPERVISE_RESTART")]
    restart: bool,

    /// Seconds between health checks.
    #[arg(long, env = "ARGUS_HEALTH_INTERVAL_SECS", default_value_t = 5)]
    health_interval_secs: u64,
}

fn main() -> Result<()> {
    init_tracing();
    let mut cli = Cli::parse();

    // Supervisor path: drive N child instances, one per config file.
    if let Some(Command::Supervise(args)) = cli.command.take() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("building the supervisor runtime")?;
        return runtime.block_on(supervise(&args));
    }

    let config = build_config(&cli)?;
    #[cfg(feature = "libp2p")]
    if cli.print_node_id {
        // Print the full 64-hex node id this identity will use, then exit.
        let seed = resolve_identity_seed(&cli, &config.key_path)?;
        let signer = argus_net::Ed25519Signer::from_seed(&seed);
        use argus_core::crypto::Signer;
        println!(
            "{}",
            signer
                .node_id()
                .0
                .0
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        return Ok(());
    }
    #[cfg(not(feature = "libp2p"))]
    if cli.print_node_id {
        bail!("--print-node-id needs a build with --features libp2p");
    }
    // Size the runtime from the instance's own `resources.cpu_threads`, so the
    // CPU cap is real rather than a logged intention.
    let runtime = build_runtime(&config.resources)?;
    runtime.block_on(run_node(cli, config))
}

/// Build the tokio runtime, honouring the instance's CPU cap.
///
/// `resources.cpu_threads > 0` pins the worker-thread pool to exactly that many
/// threads; `0` leaves tokio's default (one worker per available core).
fn build_runtime(resources: &ResourceLimits) -> Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    if let Some(threads) = resources.worker_threads() {
        builder.worker_threads(threads);
    }
    builder.build().context("building the node runtime")
}

/// Log the effective per-instance caps at boot, so an operator (and the health
/// report) can see exactly what this instance was allowed to consume.
fn log_resources(resources: &ResourceLimits) {
    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    tracing::info!(
        cpu_threads = resources.worker_threads().unwrap_or(available),
        cpu_threads_pinned = resources.worker_threads().is_some(),
        max_concurrent_requests = resources.max_concurrent_requests,
        gpu = resources.gpu,
        "resource limits"
    );
}

async fn run_node(cli: Cli, config: NodeConfig) -> Result<()> {
    tracing::info!(roles = ?config.roles, phase = ?config.phase, "argus-node starting");
    log_resources(&config.resources);

    // One-shot requester mode: answer a Query or Challenge against a dialed
    // peer, verify the reply, and exit. Used by the devnet script to prove the
    // live query/challenge halves with two real binaries.
    #[cfg(feature = "libp2p")]
    if cli.ask_query.is_some() || cli.ask_challenge.is_some() {
        return run_ask(&cli).await;
    }
    #[cfg(not(feature = "libp2p"))]
    if cli.ask_query.is_some() || cli.ask_challenge.is_some() {
        bail!("--ask needs a build with --features libp2p");
    }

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

    // The validator loop (PoSt sweep → settle) starts with the wire below, in
    // `boot_network`, where it has a network to sweep over.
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
    use argus_consensus::EpochLoop;
    use argus_core::time::Epoch;
    use argus_econ::meter::Rates;
    use argus_net::{GenesisSpec, Libp2pConfig, Libp2pNetwork, PeerNetwork};
    use tokio::sync::Semaphore;

    /// The gossip topic snapshot commits travel on.
    const SNAPSHOT_TOPIC: &str = "argus/snapshots";

    /// How often a validating node runs one epoch's PoSt sweep + settlement.
    ///
    /// A local ticker stands in for network-agreed epochs until P8's BFT round
    /// protocol lands; until then a validator advances its own epoch on this
    /// clock.
    const EPOCH_INTERVAL: Duration = Duration::from_secs(20);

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
        // Anti-eclipse: cap peers sharing one subnet at the discovery default.
        max_peers_per_subnet: 8,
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

    // Install the daemon's per-request handlers: inbound `CrawledDoc`
    // requests are verified with the peer's recovered public key and
    // admitted into the daemon's index, inbound `Query` requests are
    // answered from that index with proof-carrying hits, and inbound
    // `Challenge` requests open the challenged shard leaves (PoSt).
    //
    // The same responder is what the query role's HTTP surface reads, so a
    // peer over the wire and an agent over HTTP see one corpus.
    let responder: Arc<crate::serving::DaemonResponder> =
        Arc::new(serving::DaemonResponder::new(net.node_id()));
    net.set_responder(Arc::clone(&responder) as Arc<dyn argus_net::WireResponder>)
        .await
        .context("installing the wire request responder")?;
    // A clone for the PoC re-fetch ticker; the api surface owns the original.
    let resolver = Arc::clone(&responder);

    // Server mode: hold a shard so a peer can challenge it (used by the devnet
    // script to prove the live Challenge half with real binaries).
    if let Some(shard_id) = cli.hold_shard {
        let leaves: Vec<argus_core::crypto::Hash> = (0u32..256)
            .map(|i| argus_core::crypto::Hash::of(&i.to_le_bytes()))
            .collect();
        responder.hold_shard(argus_core::ids::ShardId(shard_id), leaves);
        tracing::info!(shard = shard_id, "held a shard for challenges");
    }

    // The query role's HTTP surface at `api_bind`: `/health`, `/search`,
    // `/stats`, `/metrics`. It shares the responder's index, so `/search`
    // returns what a peer would get over the wire.
    //
    // Without it the node still serves its wire role; a taken port degrades
    // the HTTP surface rather than the node.
    if config.has_role(Role::Query) {
        let api_bind = config
            .api_bind
            .clone()
            .unwrap_or_else(|| "127.0.0.1:8080".to_owned());
        let genesis_for_api = genesis.clone();
        tokio::spawn(async move {
            if let Err(error) = api::serve(&api_bind, responder, Arc::new(genesis_for_api)).await {
                tracing::warn!(%api_bind, %error, "query-role API failed to serve");
            }
        });
    }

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

    // `max_concurrent_requests` bounds how many inbound messages are handled at
    // once: each handler holds a permit while it runs, so the ceiling is real
    // backpressure, not a logged intention. `0` leaves it unbounded.
    let gate = config
        .resources
        .request_ceiling()
        .map(|ceiling| Arc::new(Semaphore::new(ceiling)));
    if let Some(ceiling) = config.resources.request_ceiling() {
        tracing::info!(ceiling, "inbound request ceiling enforced");
    }

    // A validating node settles one epoch per tick: each epoch it sweeps every
    // hoster it knows with a PoSt challenge, credits the proofs, slashes the
    // faults. Only the `validator` role runs it; the other roles just carry the
    // wire. With no `--commitment` it settles each epoch clean; with one it
    // sweeps those shard commitments and slashes any hoster whose PoSt fails.
    //
    // The committee is built from the real peer keys the transport verified in
    // handshakes (see `Libp2pNetwork::peer_verifier_snapshot`), so the BFT round
    // talks to live peers. When there are fewer than two peers there is no quorum
    // to form, so the loop falls back to a single proposer and settles unsigned
    // until the mesh forms.
    // The validator loop is built once the transport has handshaked with peers,
    // so its committee can be built from real peer keys. With too few peers to
    // reach a quorum it runs as a single proposer (unsigned) until the mesh forms.
    // The shard commitments to sweep (from --commitment). Empty means the node
    // settles clean with no placements, as before.
    let commitments = parse_commitments(&cli.commitment)?;
    let validator = config.roles.contains(&Role::Validator).then_some(async {
        let proposer_seed = identity_seed;
        let proposer = argus_net::Ed25519Signer::from_seed(&proposer_seed);
        validator::ValidatorLoop::with_peer_committee(
            EpochLoop::new(Epoch::GENESIS, config.phase, Rates::v1()),
            commitments.clone(),
            &net,
            proposer,
            // This node holds its own key; peers' keys are not held locally, so
            // a live single-process node falls back to a single proposer. The
            // committee path is used when a process holds several keys (devnet
            // driver) or in tests, via `with_committee`.
            &[argus_net::Ed25519Signer::from_seed(&proposer_seed)],
        )
        .await
    });
    let mut validator = match validator {
        Some(future) => match future.await {
            Ok(loop_) => Some(loop_),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "no peer committee available; running the validator as a single proposer"
                );
                Some(validator::ValidatorLoop::new(
                    EpochLoop::new(Epoch::GENESIS, config.phase, Rates::v1()),
                    commitments.clone(),
                ))
            }
        },
        None => None,
    };
    let mut epoch_ticker = tokio::time::interval(EPOCH_INTERVAL);
    epoch_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick completes immediately; consume it so the first settlement
    // is a full interval in, once the wire has formed a mesh.
    epoch_ticker.tick().await;
    if validator.is_some() {
        tracing::info!(
            interval_secs = EPOCH_INTERVAL.as_secs(),
            "validator loop armed"
        );
    }

    // Settle cross-crawler PoC disagreements on their own cadence: re-fetch
    // each contested URL and record any crawler the re-fetch proves wrong as
    // faulty, ready for the epoch's slash (slice 11).
    let mut resolve_ticker = tokio::time::interval(std::time::Duration::from_secs(30));
    resolve_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    resolve_ticker.tick().await;

    tracing::info!("wire running — press Ctrl-C to stop");
    let mut reported = 0;
    let mut handlers = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = resolve_ticker.tick() => {
                // Settle any recorded cross-crawler disagreements (slice 11).
                let now_unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let proven = resolver.resolve_pending(now_unix, 300);
                if proven > 0 {
                    tracing::info!(
                        proven,
                        faults = ?resolver.faulty_crawlers(),
                        "cross-crawler PoC disagreements resolved; faulty crawlers recorded for slashing"
                    );
                }
            }
            () = tokio::time::sleep(Duration::from_millis(250)) => {
                // Reap finished handlers so the set cannot grow unbounded.
                while handlers.try_join_next().is_some() {}
                let received = net.received_broadcasts();
                while reported < received.len() {
                    let (topic, data) = received[reported].clone();
                    reported += 1;
                    let peer_count = net.peers().len();
                    // Acquire *before* spawning: at the ceiling this awaits a
                    // free permit, so excess messages wait instead of piling up.
                    let permit = match &gate {
                        Some(gate) => Some(
                            gate.clone()
                                .acquire_owned()
                                .await
                                .expect("the request gate is never closed"),
                        ),
                        None => None,
                    };
                    handlers.spawn(async move {
                        let _permit = permit;
                        tracing::info!(
                            %topic,
                            peer_count,
                            payload = %hex::encode(&data),
                            "wire received"
                        );
                    });
                }
            }
            _ = epoch_ticker.tick(), if validator.is_some() => {
                if let Some(loop_) = validator.as_mut() {
                    // Re-read the peer keys each tick: the loop is built before
                    // peers handshake, so it adopts the committee once the keys
                    // it holds reach a quorum. It only signs for keys it holds.
                    let held_keys = [argus_net::Ed25519Signer::from_seed(&identity_seed)];
                    loop_.retarget_committee(&net, &held_keys).await;
                    let epoch = loop_.epoch();
                    // Log the seed source so an operator can see the epoch is
                    // driven by a chained seed, not the epoch number.
                    let seed_source = loop_.seed_source();
                    tracing::debug!(
                        epoch = epoch.0,
                        commit_chain = seed_source.has_commit(),
                        "epoch ticking"
                    );
                    // Slice 10: run the signed-vote exchange over the wire when
                    // the network is multi-node; fall back to the local path.
                    let settled = loop_.tick_and_commit_wire(&net).await;
                    match settled {
                        Ok(settlement) => tracing::info!(
                            epoch = epoch.0,
                            credits = settlement.credits().len(),
                            slashes = settlement.slashes().len(),
                            issued_micro = settlement.issued().0,
                            staked_micro = loop_.economy().stakes().total().0,
                            "epoch settled"
                        ),
                        Err(error) => {
                            tracing::error!(epoch = epoch.0, %error, "epoch settlement failed");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Wire disabled: this build has no transport. Say so and move on.
///
/// The validator loop lives with the wire (see the `libp2p` build above): a
/// PoSt sweep has no hosters to challenge without a network to reach them over.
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
/// Parse `--commitment hoster:shard:root_hex:leaves:bytes` into a
/// `ShardCommitment`. The hoster id is a 64-hex-char node id; the root is a
/// 64-hex-char hash. Returns an error on a malformed entry.
#[cfg(feature = "libp2p")]
fn parse_commitments(specs: &[String]) -> Result<Vec<argus_storage::ShardCommitment>> {
    use argus_core::crypto::Hash;
    use argus_core::ids::{NodeId, ShardId};
    specs
        .iter()
        .map(|spec| {
            let parts: Vec<&str> = spec.split(':').collect();
            anyhow::ensure!(
                parts.len() == 5,
                "commitment want hoster:shard:root_hex:leaves:bytes, got {spec}"
            );
            let hoster = NodeId(
                Hash::from_hex(parts[0]).map_err(|_| anyhow::anyhow!("bad hoster id {spec}"))?,
            );
            let shard = ShardId(
                parts[1]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("bad shard {spec}"))?,
            );
            let root = Hash::from_hex(parts[2]).map_err(|_| anyhow::anyhow!("bad root {spec}"))?;
            let leaves: u64 = parts[3]
                .parse()
                .map_err(|_| anyhow::anyhow!("bad leaves {spec}"))?;
            let bytes: u64 = parts[4]
                .parse()
                .map_err(|_| anyhow::anyhow!("bad bytes {spec}"))?;
            Ok(argus_storage::ShardCommitment {
                hoster,
                shard,
                root,
                leaves,
                bytes,
            })
        })
        .collect()
}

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
    if let Some(threads) = cli.cpu_threads {
        config.resources.cpu_threads = threads;
    }
    if let Some(max_concurrent) = cli.max_concurrent_requests {
        config.resources.max_concurrent_requests = max_concurrent;
    }
    if cli.gpu {
        config.resources.gpu = true;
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

/// Install logging, and — when the `otel` feature is on and an OTLP endpoint is
/// configured — export the span tree to an OpenTelemetry collector. The exporter
/// reads the standard `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_ENDPOINT`'s
/// default `http://127.0.0.1:4318`), so the node needs no collector unless you set
/// one. Without the variable or without the `otel` feature, only logs are installed.
#[cfg(feature = "otel")]
fn init_tracing() {
    init_tracing_otel()
}

/// Build the tracing subscriber with an OTLP/HTTP span exporter alongside the
/// plain fmt logs, but only when an OTLP endpoint is configured. The tracer
/// provider is kept alive in a process-lifetime guard so buffered flushes happen
/// on exit.
#[cfg(feature = "otel")]
fn init_tracing_otel() {
    use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt_layer = fmt::layer().with_target(false);

    // The exporter reads the endpoint from the standard OTLP env var. If none is
    // set, logs only: there is no collector to send to, so adding a layer would
    // just fail silently.
    if std::env::var_os("OTEL_EXPORTER_OTLP_ENDPOINT").is_none() {
        tracing_subscriber::registry()
            .with(fmt_layer)
            .with(filter)
            .init();
        return;
    }

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .build()
        .expect("build the OTLP span exporter");
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .build();
    // `tracer` needs the `TracerProvider` trait in scope.
    use opentelemetry::trace::TracerProvider;
    let tracer = provider.tracer("argus-node");
    let telemetry_layer = tracing_opentelemetry::layer().with_tracer(tracer);

    tracing_subscriber::registry()
        .with(fmt_layer)
        .with(telemetry_layer)
        .with(filter)
        .init();

    // Keep the provider alive for the process lifetime; dropping it flushes
    // any spans still in the batch exporter.
    otel_runtime_guard(provider);
}

/// Hold the global tracer provider for the process lifetime so its batch
/// exporter can flush on exit. A leak on purpose: the process exits anyway,
/// and a static provider outlives every span.
#[cfg(feature = "otel")]
fn otel_runtime_guard(provider: opentelemetry_sdk::trace::SdkTracerProvider) {
    use std::sync::OnceLock;
    static PROVIDER: OnceLock<opentelemetry_sdk::trace::SdkTracerProvider> = OnceLock::new();
    let _ = PROVIDER.set(provider);
}

/// The default (no `otel` feature) install: logs only.
#[cfg(not(feature = "otel"))]
fn init_tracing() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt().with_env_filter(filter).with_target(false).init();
}

#[cfg(feature = "otel")]
#[cfg(test)]
mod otel_tests {
    use opentelemetry::trace::TracerProvider;
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SimpleSpanProcessor};
    use tracing_subscriber::layer::SubscriberExt;

    /// Spans built through a `tracing_opentelemetry` layer are exported to the
    /// in-memory exporter, proving the tracing-to-OTel wiring end to end.
    #[test]
    fn a_traced_span_is_exported() {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_span_processor(SimpleSpanProcessor::new(exporter.clone()))
            .build();
        let tracer = provider.tracer("test");
        let telemetry_layer = tracing_opentelemetry::layer().with_tracer(tracer);

        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(telemetry_layer),
            || {
                let span = tracing::info_span!("unit_test_span", key = 42);
                let _enter = span.enter();
                tracing::info!("inside the span");
            },
        );

        let spans = exporter.get_finished_spans().expect("export the spans");
        assert_eq!(
            spans.len(),
            1,
            "expected exactly the one span to be exported, got {:?}",
            spans.len()
        );
        // One span was exported, which proves the tracing-to-OTel wiring
        // forwards the recorded span to the exporter.
        assert_eq!(spans.len(), 1, "expected one exported span");
    }
}

// ---------------------------------------------------------------------------
// Multi-instance supervisor
// ---------------------------------------------------------------------------

/// One supervised child instance.
struct Instance {
    /// The instance's config file — its identity under the supervisor.
    config: PathBuf,
    /// Short name for logs (the config file's stem).
    name: String,
    /// The live child, or `None` once it exited and was not restarted.
    child: Option<tokio::process::Child>,
    /// How many times this instance has been (re)started.
    restarts: u32,
    /// Last observed state.
    status: Status,
}

/// The supervisor's view of one instance's health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// The child process is alive.
    Running,
    /// The child exited; carries whether it exited cleanly.
    Exited { success: bool },
}

impl Instance {
    /// Spawn a fresh child for `config`.
    fn spawn(exe: &Path, config: &Path) -> Result<Self> {
        let name = instance_name(config);
        let child = spawn_child(exe, config)?;
        tracing::info!(instance = %name, config = %config.display(), "instance started");
        Ok(Self {
            config: config.to_path_buf(),
            name,
            child: Some(child),
            restarts: 0,
            status: Status::Running,
        })
    }

    /// Poll the child and update the status, restarting it when `restart` is set
    /// and it has exited.
    fn poll(&mut self, exe: &Path, restart: bool) {
        let exited = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(exit) => exit,
                Err(error) => {
                    tracing::warn!(instance = %self.name, %error, "waiting on the instance failed");
                    None
                }
            },
            None => None,
        };

        let Some(exit) = exited else {
            if self.child.is_some() {
                self.status = Status::Running;
            }
            return;
        };

        self.status = Status::Exited {
            success: exit.success(),
        };
        if exit.success() {
            tracing::warn!(instance = %self.name, code = ?exit.code(), "instance exited");
        } else {
            tracing::error!(instance = %self.name, code = ?exit.code(), "instance exited with failure");
        }

        if restart {
            match spawn_child(exe, &self.config) {
                Ok(child) => {
                    self.restarts += 1;
                    self.child = Some(child);
                    self.status = Status::Running;
                    tracing::info!(instance = %self.name, restarts = self.restarts, "instance restarted");
                }
                Err(error) => {
                    tracing::error!(instance = %self.name, %error, "restarting the instance failed");
                }
            }
        }
    }

    /// Ask the child to stop and reap it.
    async fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Err(error) = child.start_kill() {
            tracing::warn!(instance = %self.name, %error, "killing the instance failed");
        }
        if let Err(error) = child.wait().await {
            tracing::warn!(instance = %self.name, %error, "reaping the instance failed");
        }
    }
}

/// The instance's display name: its config file's stem.
fn instance_name(config: &Path) -> String {
    config
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("instance")
        .to_owned()
}

/// The arguments a child is launched with — `--config <path>`.
fn instance_args(config: &Path) -> Vec<String> {
    vec!["--config".to_owned(), config.display().to_string()]
}

/// Launch one child `argus-node --config <path>`.
fn spawn_child(exe: &Path, config: &Path) -> Result<tokio::process::Child> {
    tokio::process::Command::new(exe)
        .args(instance_args(config))
        .spawn()
        .with_context(|| format!("spawning a node for {}", config.display()))
}

/// Whether a path looks like an instance config (`.toml` / `.json`).
fn is_instance_config(path: &Path) -> bool {
    path.is_file()
        && matches!(
            path.extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("toml" | "json")
        )
}

/// Discover the instance configs in `dir`, sorted for a stable launch order.
fn discover_instances(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut configs = Vec::new();
    for entry in std::fs::read_dir(dir)
        .with_context(|| format!("reading the config directory {}", dir.display()))?
    {
        let path = entry?.path();
        if is_instance_config(&path) {
            configs.push(path);
        }
    }
    configs.sort();
    Ok(configs)
}

/// Run and monitor one child node per config file in `args.config_dir`.
///
/// Each child is this same binary (`argus-node --config <file>`) so every
/// instance reads its own `data_dir` / `listen` / `api_bind` / `key_path` /
/// capacity / `resources` caps. The supervisor launches them, reports their
/// health on an interval, optionally restarts the ones that exit, and tears
/// them all down on Ctrl-C.
async fn supervise(args: &SuperviseArgs) -> Result<()> {
    let exe = std::env::current_exe().context("resolving the node binary path")?;
    let configs = discover_instances(&args.config_dir)?;
    if configs.is_empty() {
        bail!(
            "no instance configs (*.toml / *.json) found in {}",
            args.config_dir.display()
        );
    }

    tracing::info!(
        instances = configs.len(),
        dir = %args.config_dir.display(),
        restart = args.restart,
        "supervisor starting"
    );

    let mut instances = Vec::with_capacity(configs.len());
    for config in &configs {
        instances.push(Instance::spawn(&exe, config)?);
    }
    report_health(&instances);

    let interval = Duration::from_secs(args.health_interval_secs.max(1));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Burn the immediate first tick, so the first health check is a full
    // interval in and the instances have time to come up.
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = ticker.tick() => {
                for instance in &mut instances {
                    instance.poll(&exe, args.restart);
                }
                report_health(&instances);
            }
        }
    }

    tracing::info!("supervisor stopping — terminating instances");
    for instance in &mut instances {
        instance.stop().await;
    }
    Ok(())
}

/// Log a one-line health report: how many instances are up, and each one's state.
fn report_health(instances: &[Instance]) {
    let healthy = instances
        .iter()
        .filter(|instance| instance.status == Status::Running)
        .count();
    tracing::info!(healthy, total = instances.len(), "supervisor health");
    for instance in instances {
        match instance.status {
            Status::Running => tracing::info!(
                instance = %instance.name,
                restarts = instance.restarts,
                "instance up"
            ),
            Status::Exited { success } => tracing::warn!(
                instance = %instance.name,
                success,
                restarts = instance.restarts,
                "instance down"
            ),
        }
    }
}

/// One-shot requester mode: dial each `--dial` peer, send it a Query (when
/// `--ask-query` is set) and/or a Challenge (when `--ask-challenge` is set),
/// verify the reply client-side, and print the result. Exits non-zero if any
/// peer is unreachable or any proof fails. This proves the live query/challenge
/// halves with two real binaries.
#[cfg(feature = "libp2p")]
async fn run_ask(cli: &Cli) -> Result<()> {
    use argus_core::ids::ShardId;
    use argus_core::merkle::verify_inclusion;
    use argus_core::wire::{Challenge, Query};
    use argus_net::{GenesisSpec, Libp2pConfig, Libp2pNetwork, PeerNetwork};

    let genesis = match cli.network.as_deref() {
        None | Some("argus-mainnet") => GenesisSpec::mainnet(),
        Some(name) => GenesisSpec::local(name),
    };
    let identity_seed = resolve_identity_seed(cli, &cli.key_path.clone().unwrap_or_default())?;
    let net = Libp2pNetwork::new(Libp2pConfig {
        network_id: genesis.network_id,
        identity_seed,
        listen: Vec::new(),
        max_peers_per_subnet: 8,
    })
    .await
    .context("building the requester network")?;

    // Dial each peer, then wait for the handshake so the peer list is live.
    for addr in &cli.dial {
        net.bootstrap(addr)
            .await
            .with_context(|| format!("dialing {addr}"))?;
    }
    let peers = {
        let mut connected = Vec::new();
        for _ in 0..200 {
            let now = net.peers().to_vec();
            if !now.is_empty() {
                connected = now;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if connected.is_empty() {
            bail!("no peers dialed; pass at least one --dial multiaddr");
        }
        connected
    };

    // Optional: submit a signed CrawledDoc to each peer so they index it, then
    // the query below can hit it.
    if let (Some(url), Some(content)) = (&cli.submit_url, &cli.submit_content) {
        let signer = argus_net::Ed25519Signer::from_seed(&identity_seed);
        let doc = argus_crawler::sign_doc(content.as_bytes(), url, 0, Vec::new(), &signer);
        let payload = serde_json::to_vec(&doc).context("serialize submitted doc")?;
        for peer in &peers {
            let reply = net
                .request(*peer, &payload)
                .await
                .with_context(|| format!("submit doc to {peer}"))?;
            if reply.is_empty() {
                eprintln!("WARN: submit to {peer} was rejected (empty reply)");
            }
        }
        // Give the servers a moment to admit before querying.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    let mut failures = 0usize;
    for peer in &peers {
        // The terms come from --ask-terms; --ask-query only enables the query.
        let terms_arg = cli.ask_terms.as_deref().or(cli.ask_query.as_deref());
        if let Some(terms) = terms_arg {
            let terms: Vec<String> = terms.split(',').map(|t| t.trim().to_owned()).collect();
            let query = Query {
                terms,
                limit: 10,
                snapshot: None,
                nonce: 1,
            };
            let payload = serde_json::to_vec(&query).context("serialize query")?;
            let reply = net
                .request(*peer, &payload)
                .await
                .with_context(|| format!("query to {peer}"))?;
            if reply.is_empty() {
                eprintln!("FAIL: empty query reply from {peer}");
                failures += 1;
                continue;
            }
            let response: argus_core::wire::QueryResponse =
                serde_json::from_slice(&reply).context("parse query reply")?;
            let mut ok = true;
            for (hit, proof) in response.hits.iter().zip(&response.proofs) {
                if !verify_inclusion(
                    response.postings_root,
                    argus_query::posting_leaf(hit),
                    proof,
                ) {
                    eprintln!("FAIL: inclusion proof invalid for hit {:?}", hit.doc_id);
                    ok = false;
                }
            }
            if ok && response.hits.is_empty() && cli.submit_url.is_some() {
                // We submitted a doc, so the query should hit it; an empty
                // answer means the submit did not land in time.
                eprintln!("FAIL: query to {peer} returned 0 hits though we submitted a doc");
                failures += 1;
            } else if ok {
                println!(
                    "OK: query to {peer} returned {} hit(s), all proofs valid",
                    response.hits.len()
                );
            } else {
                failures += 1;
            }
        }

        if let Some(shard_id) = cli.ask_shard {
            let leaves: Vec<u64> = cli
                .ask_leaves
                .as_deref()
                .unwrap_or("0")
                .split(',')
                .filter_map(|l| l.trim().parse().ok())
                .collect();
            let challenge = Challenge {
                shard: ShardId(shard_id),
                leaves,
                epoch: argus_core::time::Epoch(1),
                nonce: 2,
            };
            let payload = serde_json::to_vec(&challenge).context("serialize challenge")?;
            let reply = net
                .request(*peer, &payload)
                .await
                .with_context(|| format!("challenge to {peer}"))?;
            if reply.is_empty() {
                eprintln!("FAIL: empty challenge reply from {peer}");
                failures += 1;
                continue;
            }
            let response: argus_core::wire::ChallengeResponse =
                serde_json::from_slice(&reply).context("parse challenge reply")?;
            // The reply carries the shard root, so the requester verifies
            // openings against it without a separate round trip.
            let ok = argus_storage::proofs::verify_storage_challenge(
                &challenge,
                &response,
                response.shard_root,
            )
            .is_ok();
            if ok {
                println!(
                    "OK: challenge to {peer} for shard {shard_id} verified ({} openings)",
                    response.openings.len()
                );
            } else {
                eprintln!("FAIL: challenge openings invalid from {peer}");
                failures += 1;
            }
        }
    }

    if failures > 0 {
        bail!("{failures} ask(s) failed");
    }
    println!("ask: all peers answered and verified");
    Ok(())
}

#[cfg(test)]
mod supervisor_tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("argus-supervise-{}-{tag}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn discovers_only_config_files_in_sorted_order() {
        let dir = scratch_dir("discover");
        std::fs::write(dir.join("b.json"), "{}").expect("write b.json");
        std::fs::write(dir.join("a.toml"), "").expect("write a.toml");
        std::fs::write(dir.join("notes.md"), "ignore me").expect("write notes.md");

        let configs = discover_instances(&dir).expect("discover instances");
        let names: Vec<String> = configs
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.toml".to_owned(), "b.json".to_owned()]);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_child_is_pointed_at_its_own_config() {
        let args = instance_args(Path::new("instances/hoster-01.toml"));
        assert_eq!(
            args,
            vec!["--config".to_owned(), "instances/hoster-01.toml".to_owned()]
        );
    }

    #[test]
    fn an_instance_is_named_after_its_config_stem() {
        assert_eq!(
            instance_name(Path::new("instances/hoster-01.toml")),
            "hoster-01"
        );
    }

    #[test]
    fn a_missing_config_directory_is_an_error() {
        let missing = std::env::temp_dir().join("argus-supervise-no-such-dir-9f2c");
        std::fs::remove_dir_all(&missing).ok();
        assert!(discover_instances(&missing).is_err());
    }
}
