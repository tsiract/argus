//! The real libp2p transport — the wire Argus actually runs on.
//!
//! This is the production [`PeerNetwork`]; [`crate::MockNetwork`] is its
//! in-process stand-in for tests. It speaks **QUIC** (TLS 1.3 built in) and
//! stacks five libp2p behaviours on top:
//!
//! - `handshake` — a `request-response` protocol carrying the signed
//!   [`Handshake`] preamble. It is the *same-network* gate: two peers whose
//!   [`NetworkId`] differs refuse each other before a byte of payload is
//!   trusted (see [`crate::handshake`]).
//! - `wire` — a `request-response` protocol for opaque application payloads
//!   (the [`argus_core::wire`] types encode to bytes and ride here).
//! - `gossip` — **gossipsub**, for snapshot/announcement broadcast by topic.
//! - `identify` — libp2p's own `identify` protocol, which yields a peer's
//!   listen addrs and advertised protocols as soon as a connection forms.
//! - `kad` — the **Kademlia DHT**, whose provider records answer "who holds
//!   shard 42?" (keyed by [`ShardId`]). It is discovery layer 3: once a node
//!   reaches one seed, the DHT makes it self-sustaining (see
//!   `docs/bootstrap/joining-and-sync.md` §2).
//!
//! # Identity: two ids, deterministically linked
//!
//! A node has a libp2p [`PeerId`] (the transport identity QUIC authenticates)
//! and an Argus [`NodeId`] (BLAKE3 of the Ed25519 public key). Both are derived
//! from the same 32-byte seed, so they are linked — but a `PeerId` is a hash of
//! the *libp2p-encoded* key and a `NodeId` is a hash of the *raw* key, so one
//! cannot be computed from the other. The handshake closes that gap: it carries
//! the signer's public key, so a peer learns the other's `NodeId` and binds it
//! to the connection's `PeerId`.
//!
//! # Why the handshake binds to the connection
//!
//! `Handshake::transport_binding` is set to a hash of the ordered pair of
//! libp2p `PeerId`s on the connection, which *both* ends can compute from what
//! they already know. A captured handshake therefore cannot be replayed onto a
//! different connection: the binding would not match, and
//! [`Handshake::verify`] rejects it.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, StreamExt};
use libp2p::gossipsub::{self, IdentTopic, MessageAuthenticity};
use libp2p::identity::Keypair;
use libp2p::kad::{
    self,
    store::{MemoryStore, MemoryStoreConfig},
};
use libp2p::request_response::{self, ProtocolSupport};
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{Multiaddr, PeerId, StreamProtocol, Swarm};
use tokio::sync::{mpsc, oneshot};

use argus_core::crypto::{Hash, Signer as _};
use argus_core::ids::{NodeId, ShardId};
use argus_core::{ArgusError, Result};

use crate::PeerNetwork;
use crate::WireRequest;
use crate::discovery::{Admit, DiscoveryConfig, DiscoveryService, SubnetId};
use crate::genesis::NetworkId;
use crate::handshake::Handshake;
use crate::signer::{Ed25519Signer, Ed25519Verifier};

/// `request-response` protocol for the signed [`Handshake`] preamble.
const HANDSHAKE_PROTOCOL: StreamProtocol = StreamProtocol::new("/argus/handshake/1");
/// `request-response` protocol for opaque application payloads.
const WIRE_PROTOCOL: StreamProtocol = StreamProtocol::new("/argus/wire/1");
/// Kademlia DHT protocol — provider records keyed by `ShardId`.
const KAD_PROTOCOL: StreamProtocol = StreamProtocol::new("/argus/kad/1");
/// Domain separation for shard provider-record keys in the DHT.
const SHARD_KEY_DOMAIN: &[u8] = b"argus-shard-provider-v1";
/// Caps for the Kademlia `MemoryStore` — the DHT's provider-record and record
/// bounds (`docs/ranking.md` §6 needs the store bounded so a Sybil cannot grow
/// it without limit; these are explicit rather than the silent defaults).
///
/// - `max_records`: total stored records.
/// - `max_providers_per_key`: provider records kept for one shard key (bounded
///   by the replication factor so a key cannot accumulate an unbounded peer
///   list).
/// - `max_provided_keys`: how many shard keys this node advertises as a
///   provider, bounding what one hoster can broadcast.
const KAD_MAX_RECORDS: usize = 4096;
const KAD_MAX_PROVIDERS_PER_KEY: usize = 64;
const KAD_MAX_PROVIDED_KEYS: usize = 4096;
/// Protocol version string advertised over libp2p `identify`.
const IDENTIFY_PROTOCOL: &str = "/argus/1";
/// Agent version advertised over libp2p `identify`.
const AGENT_VERSION: &str = concat!("argus-node/", env!("CARGO_PKG_VERSION"));
/// Domain separation for the connection binding hash.
const BINDING_DOMAIN: &[u8] = b"argus-conn-binding-v1";
/// Upper bound on a single framed message (guards against a hostile length).
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// How long a connection may idle with no streams open before it is closed.
const IDLE_CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);
/// Transport-level cap on simultaneous established connections (all peers).
const MAX_ESTABLISHED_CONNECTIONS: u32 = 128;
/// Transport-level cap on established connections to any single peer.
const MAX_ESTABLISHED_PER_PEER: u32 = 2;
/// Transport-level cap on connections still negotiating (incoming or outgoing).
const MAX_PENDING_CONNECTIONS: u32 = 64;

/// A broadcast received over gossipsub: the topic and the raw payload.
type Broadcast = (String, Vec<u8>);

/// A trivial length-prefixed codec shared by both `request-response` protocols.
///
/// The framing is a 4-byte big-endian length followed by that many body bytes.
/// Both protocols carry opaque `Vec<u8>`: the *protocol* decides the meaning
/// (a handshake vs. an application request), the codec only decides the shape.
#[derive(Clone, Copy, Default)]
struct FramedCodec;

#[async_trait]
impl request_response::Codec for FramedCodec {
    type Protocol = StreamProtocol;
    type Request = Vec<u8>;
    type Response = Vec<u8>;

    async fn read_request<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
    ) -> std::io::Result<Vec<u8>>
    where
        T: AsyncRead + Unpin + Send,
    {
        read_frame(io).await
    }

    async fn read_response<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
    ) -> std::io::Result<Vec<u8>>
    where
        T: AsyncRead + Unpin + Send,
    {
        read_frame(io).await
    }

    async fn write_request<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
        req: Vec<u8>,
    ) -> std::io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, &req).await
    }

    async fn write_response<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
        res: Vec<u8>,
    ) -> std::io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, &res).await
    }
}

/// Read one length-prefixed frame, rejecting an implausible length.
async fn read_frame<T: AsyncRead + Unpin + Send>(io: &mut T) -> std::io::Result<Vec<u8>> {
    let mut len_bytes = [0u8; 4];
    io.read_exact(&mut len_bytes).await?;
    let len = u32::from_be_bytes(len_bytes) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame exceeds the maximum size",
        ));
    }
    let mut body = vec![0u8; len];
    io.read_exact(&mut body).await?;
    Ok(body)
}

/// Write one length-prefixed frame.
async fn write_frame<T: AsyncWrite + Unpin + Send>(io: &mut T, body: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(body.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame exceeds u32"))?;
    io.write_all(&len.to_be_bytes()).await?;
    io.write_all(body).await?;
    io.flush().await?;
    Ok(())
}

/// The combined behaviour: handshake + wire `request-response`, gossipsub,
/// identify, and the Kademlia DHT. `#[derive(NetworkBehaviour)]` generates the
/// `ToSwarm` event enum (`BehaviourEvent`) whose variants mirror these fields.
#[derive(NetworkBehaviour)]
struct Behaviour {
    handshake: request_response::Behaviour<FramedCodec>,
    wire: request_response::Behaviour<FramedCodec>,
    gossip: gossipsub::Behaviour,
    identify: libp2p::identify::Behaviour,
    kad: kad::Behaviour<MemoryStore>,
    /// Transport-level connection caps: the wire's own DoS floor, below the
    /// per-subnet diversity rule that [`DiscoveryService`] applies.
    limits: libp2p::connection_limits::Behaviour,
}

impl Behaviour {
    /// Build the behaviour, deriving the gossipsub identity from `key`.
    fn new(key: &Keypair) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let handshake = request_response::Behaviour::new(
            [(HANDSHAKE_PROTOCOL, ProtocolSupport::Full)],
            request_response::Config::default(),
        );
        let wire = request_response::Behaviour::new(
            [(WIRE_PROTOCOL, ProtocolSupport::Full)],
            request_response::Config::default(),
        );
        // Small, fast mesh: a 2-node devnet still forms a mesh within a test,
        // and `flood_publish` delivers to subscribers even before the mesh
        // stabilises, so a broadcast is never silently dropped on first contact.
        let gossip_config = gossipsub::ConfigBuilder::default()
            .heartbeat_interval(Duration::from_millis(200))
            .flood_publish(true)
            .build()?;
        let gossip =
            gossipsub::Behaviour::new(MessageAuthenticity::Signed(key.clone()), gossip_config)?;
        let identify = libp2p::identify::Behaviour::new(
            libp2p::identify::Config::new(IDENTIFY_PROTOCOL.to_owned(), key.public())
                .with_agent_version(AGENT_VERSION.to_owned()),
        );
        // The DHT is argus's own network — provider records are `ShardId → peers`.
        // A node that listens is a server: it answers DHT queries from the peers
        // that reach it (a hoster must serve provider lookups for its shards).
        // Auto-mode would keep a node behind NAT a client forever, so we set it.
        let peer_id = key.public().to_peer_id();
        let mut kad = kad::Behaviour::with_config(
            peer_id,
            MemoryStore::with_config(peer_id, dht_store_config()),
            kad::Config::new(KAD_PROTOCOL),
        );
        kad.set_mode(Some(kad::Mode::Server));
        let limits = libp2p::connection_limits::Behaviour::new(
            libp2p::connection_limits::ConnectionLimits::default()
                .with_max_established(Some(MAX_ESTABLISHED_CONNECTIONS))
                .with_max_established_per_peer(Some(MAX_ESTABLISHED_PER_PEER))
                .with_max_pending_incoming(Some(MAX_PENDING_CONNECTIONS))
                .with_max_pending_outgoing(Some(MAX_PENDING_CONNECTIONS)),
        );
        Ok(Self {
            handshake,
            wire,
            gossip,
            identify,
            kad,
            limits,
        })
    }
}

/// Configuration for a [`Libp2pNetwork`].
#[derive(Clone, Debug)]
pub struct Libp2pConfig {
    /// The Argus network to join. Peers proving a different [`NetworkId`] are
    /// dropped before any payload is trusted.
    pub network_id: NetworkId,
    /// 32-byte Ed25519 seed: the node's Argus identity, and the source of its
    /// libp2p identity, so [`NodeId`] and [`PeerId`] are deterministically
    /// linked without either being computable from the other.
    pub identity_seed: [u8; 32],
    /// Multiaddrs to listen on (e.g. `/ip4/0.0.0.0/udp/4001/quic-v1`).
    pub listen: Vec<String>,
    /// Upper bound on peers sharing one network subnet ([`SubnetId`], derived as
    /// IPv4 `/24` or IPv6 `/48`) — the **anti-eclipse** cap. `0` disables it.
    /// See [`DiscoveryConfig::max_peers_per_subnet`].
    pub max_peers_per_subnet: usize,
}

/// The Kademlia `MemoryStore` configuration for the DHT — the record and
/// provider-record caps. Exposed as a function so the caps are a single,
/// testable source of truth.
#[must_use]
fn dht_store_config() -> MemoryStoreConfig {
    MemoryStoreConfig {
        max_records: KAD_MAX_RECORDS,
        max_value_bytes: 64 * 1024,
        max_providers_per_key: KAD_MAX_PROVIDERS_PER_KEY,
        max_provided_keys: KAD_MAX_PROVIDED_KEYS,
    }
}

/// A live libp2p-backed [`PeerNetwork`].
///
/// The wrapper is a handle: the actual [`Swarm`] runs on a background task,
/// driven by commands sent over a channel and by inbound swarm events. Shared
/// maps (peer directory, listen addrs, received broadcasts) are behind a
/// [`Mutex`] so the synchronous [`PeerNetwork::peers`] accessor can read them.
pub struct Libp2pNetwork {
    commands: mpsc::UnboundedSender<Command>,
    local_peer_id: PeerId,
    node_id: NodeId,
    node_to_peer: Arc<Mutex<HashMap<NodeId, PeerId>>>,
    listen_addrs: Arc<Mutex<Vec<String>>>,
    received: Arc<Mutex<Vec<Broadcast>>>,
}

impl Libp2pNetwork {
    /// Build the transport, start listening, and spawn its driver task.
    ///
    /// Returns immediately once the swarm is constructed; connections form
    /// asynchronously as seeds are dialed and inbound peers arrive.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if the identity seed is not a valid Ed25519
    /// key, [`ArgusError::Codec`] for a malformed listen multiaddr, or
    /// [`ArgusError::Io`] / [`ArgusError::NotReady`] if the transport fails to
    /// initialise.
    pub async fn new(config: Libp2pConfig) -> Result<Self> {
        let keypair = Keypair::ed25519_from_bytes(config.identity_seed)
            .map_err(|_| ArgusError::Invariant("invalid ed25519 identity seed"))?;
        let local_peer_id = keypair.public().to_peer_id();
        let signer = Ed25519Signer::from_seed(&config.identity_seed);
        let node_id = signer.node_id();

        let mut swarm = libp2p::SwarmBuilder::with_existing_identity(keypair)
            .with_tokio()
            .with_quic()
            .with_dns()?
            .with_behaviour(Behaviour::new)
            .map_err(|e| ArgusError::NotReady(format!("libp2p behaviour: {e}")))?
            .with_swarm_config(|cfg| cfg.with_idle_connection_timeout(IDLE_CONNECTION_TIMEOUT))
            .build();

        for addr in &config.listen {
            let multiaddr: Multiaddr = addr
                .parse()
                .map_err(|e| ArgusError::Codec(format!("bad listen addr {addr}: {e}")))?;
            swarm.listen_on(multiaddr).map_err(|e| {
                ArgusError::Io(std::io::Error::other(format!("listen on {addr}: {e}")))
            })?;
        }

        let (commands, incoming) = mpsc::unbounded_channel();
        let node_to_peer = Arc::new(Mutex::new(HashMap::new()));
        let listen_addrs = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::new(Mutex::new(Vec::new()));

        let task = Driver {
            swarm,
            network_id: config.network_id,
            discovery: DiscoveryService::new(DiscoveryConfig {
                network_id: config.network_id,
                max_peers_per_subnet: config.max_peers_per_subnet,
                ..DiscoveryConfig::default()
            }),
            signer,
            node_to_peer: Arc::clone(&node_to_peer),
            peer_to_node: HashMap::new(),
            peer_verifiers: HashMap::new(),
            responder: None,
            peer_subnet: HashMap::new(),
            pending_dials: HashMap::new(),
            pending_handshakes: HashMap::new(),
            pending_requests: HashMap::new(),
            pending_provides: HashMap::new(),
            pending_provider_queries: HashMap::new(),
            listen_addrs: Arc::clone(&listen_addrs),
            received: Arc::clone(&received),
            nonce_counter: AtomicU64::new(0),
        };
        tokio::spawn(task.run(incoming));

        Ok(Self {
            commands,
            local_peer_id,
            node_id,
            node_to_peer,
            listen_addrs,
            received,
        })
    }

    /// This node's libp2p transport identity.
    #[must_use]
    pub fn local_peer_id(&self) -> PeerId {
        self.local_peer_id
    }

    /// This node's Argus identity (BLAKE3 of its Ed25519 public key).
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.node_id
    }

    /// The addresses this node is currently listening on, as strings.
    #[must_use]
    pub fn listen_addresses(&self) -> Vec<String> {
        self.listen_addrs
            .lock()
            .map(|addrs| addrs.clone())
            .unwrap_or_default()
    }

    /// Snapshot the peers this node has a verified handshake with, as
    /// `(Argus node id, verifier)`.
    ///
    /// These are the keys a committee would co-sign a commit with: the
    /// handshake proves a peer controls the key behind its `node_id`. A validator
    /// builds its committee from this map, so the BFT round talks to real peers
    /// rather than to configured stand-ins. Empty when no peer has handshaked yet.
    ///
    /// # Errors
    /// Returns an error if the transport's driver is gone.
    pub async fn peer_verifier_snapshot(
        &self,
    ) -> Result<Vec<(argus_core::ids::NodeId, Ed25519Verifier)>, argus_core::ArgusError> {
        let (reply, rx) = oneshot::channel();
        self.commands
            .send(Command::PeerVerifiers { reply })
            .map_err(|_| {
                argus_core::ArgusError::Io(std::io::Error::other(
                    "transport command channel closed",
                ))
            })?;
        rx.await.map_err(|_| {
            argus_core::ArgusError::Io(std::io::Error::other("peer verifier reply dropped"))
        })
    }

    /// Every broadcast topic/payload received so far, in arrival order.
    ///
    /// A transport has no application callback for gossip yet, so received
    /// broadcasts are buffered here for the caller (and for tests/devnet) to
    /// inspect.
    #[must_use]
    pub fn received_broadcasts(&self) -> Vec<(String, Vec<u8>)> {
        self.received
            .lock()
            .map(|msgs| msgs.clone())
            .unwrap_or_default()
    }

    /// Subscribe to a gossip `topic` so future broadcasts on it are delivered
    /// into [`received_broadcasts`](Self::received_broadcasts).
    ///
    /// # Errors
    /// [`ArgusError::NotReady`] if the driver task has stopped.
    pub async fn subscribe(&self, topic: &str) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Subscribe {
                topic: topic.to_owned(),
                reply,
            })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the subscribe".to_owned()))?
    }

    /// Announce this node as a provider of `shard` in the Kademlia DHT.
    ///
    /// Publishes a provider record (`ShardId → peers`) so a query node can
    /// resolve "who holds shard 42?" without a hardcoded directory.
    ///
    /// # Errors
    /// [`ArgusError::NotReady`] if the driver task has stopped or the local
    /// provider store rejected the record.
    pub async fn provide_shard(&self, shard: ShardId) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::ProvideShard { shard, reply })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the provide".to_owned()))?
    }

    /// Resolve the nodes that hold `shard` through the DHT.
    ///
    /// Each holder found that this node has already authenticated is recorded in
    /// the peer directory; the returned list is those holders' Argus [`NodeId`]s.
    /// (A provider is only attributed once its handshake has linked its
    /// libp2p `PeerId` to a `NodeId`.)
    ///
    /// # Errors
    /// [`ArgusError::NotReady`] if the driver task has stopped.
    pub async fn find_shard_providers(&self, shard: ShardId) -> Result<Vec<NodeId>> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::FindProviders { shard, reply })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the query".to_owned()))?
    }

    /// Dial a seed address that may omit the `/p2p/<peerid>` suffix.
    ///
    /// A hardcoded or DNS-resolved seed (`/dns4/host/udp/4001/quic-v1`) does not
    /// name a peer id, so this is best-effort: the dial is accepted and the
    /// handshake completes asynchronously once the connection forms, at which
    /// point the peer joins [`peers`](PeerNetwork::peers).
    ///
    /// # Errors
    /// [`ArgusError::Codec`] for a malformed multiaddr, or [`ArgusError::NotReady`]
    /// if the driver task has stopped or the swarm refused the dial.
    pub async fn bootstrap(&self, addr: &str) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Bootstrap {
                addr: addr.to_owned(),
                reply,
            })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the bootstrap".to_owned()))?
    }

    /// Install the node's [`crate::WireResponder`]: the application half that
    /// answers inbound requests (a `Query`, a `Challenge`, a `CrawledDoc`).
    ///
    /// Until one is set the transport acknowledges inbound requests with an empty
    /// frame. Install it once at boot, before dialing, so no peer's first request
    /// is answered with the empty default.
    ///
    /// # Errors
    /// [`ArgusError::NotReady`] if the driver task has stopped.
    pub async fn set_responder(&self, responder: Arc<dyn crate::WireResponder>) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::SetResponder { responder, reply })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response.await.map_err(|_| {
            ArgusError::NotReady("libp2p driver dropped the set_responder".to_owned())
        })?
    }
}

impl PeerNetwork for Libp2pNetwork {
    async fn dial(&self, multiaddr: &str) -> Result<NodeId> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Dial {
                addr: multiaddr.to_owned(),
                reply,
            })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the dial".to_owned()))?
    }

    async fn request(&self, peer: NodeId, request: &[u8]) -> Result<Vec<u8>> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Request {
                peer,
                payload: request.to_vec(),
                reply,
            })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the request".to_owned()))?
    }

    async fn broadcast(&self, topic: &str, message: &[u8]) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Broadcast {
                topic: topic.to_owned(),
                payload: message.to_vec(),
                reply,
            })
            .map_err(|_| ArgusError::NotReady("libp2p driver task has stopped".to_owned()))?;
        response
            .await
            .map_err(|_| ArgusError::NotReady("libp2p driver dropped the broadcast".to_owned()))?
    }

    fn peers(&self) -> Vec<NodeId> {
        self.node_to_peer
            .lock()
            .map(|map| map.keys().copied().collect())
            .unwrap_or_default()
    }
}

/// A request to the driver task from the [`Libp2pNetwork`] handle.
enum Command {
    /// Dial a `/p2p/<peerid>` multiaddr and complete the handshake.
    Dial {
        addr: String,
        reply: oneshot::Sender<Result<NodeId>>,
    },
    /// Send an opaque payload and await the peer's reply.
    Request {
        peer: NodeId,
        payload: Vec<u8>,
        reply: oneshot::Sender<Result<Vec<u8>>>,
    },
    /// Publish an opaque payload on a gossip topic.
    Broadcast {
        topic: String,
        payload: Vec<u8>,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Subscribe to a gossip topic so its broadcasts are delivered.
    Subscribe {
        topic: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Announce the local node as a provider of a shard in the DHT.
    ProvideShard {
        shard: ShardId,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Look up the providers of a shard in the DHT.
    FindProviders {
        shard: ShardId,
        reply: oneshot::Sender<Result<Vec<NodeId>>>,
    },
    /// Dial a seed address that may omit a `/p2p/<peerid>` suffix.
    Bootstrap {
        addr: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Snapshot the peers this node has a verified handshake with, as
    /// `(Argus node id, verifier)`, so a caller can build a consensus committee
    /// from real peer keys.
    PeerVerifiers {
        reply: oneshot::Sender<Vec<(argus_core::ids::NodeId, Ed25519Verifier)>>,
    },
    /// Install the application responder for inbound wire requests.
    SetResponder {
        responder: Arc<dyn crate::WireResponder>,
        reply: oneshot::Sender<Result<()>>,
    },
}

/// In-flight DHT provider lookup: the shard asked about and the holders found
/// so far (as authenticated [`NodeId`]s), answered when the query finishes.
struct ProviderQuery {
    shard: ShardId,
    found: BTreeSet<NodeId>,
    reply: oneshot::Sender<Result<Vec<NodeId>>>,
}

/// The background task owning the [`Swarm`].
struct Driver {
    swarm: Swarm<Behaviour>,
    network_id: NetworkId,
    discovery: DiscoveryService,
    signer: Ed25519Signer,
    node_to_peer: Arc<Mutex<HashMap<NodeId, PeerId>>>,
    peer_to_node: HashMap<PeerId, NodeId>,
    /// Each authenticated peer's public key, recovered from its verified
    /// handshake, so inbound requests carrying a peer's own signature can be
    /// checked (see [`crate::WireRequest`]).
    peer_verifiers: HashMap<PeerId, Ed25519Verifier>,
    /// The application responder for inbound requests; empty until installed.
    responder: Option<Arc<dyn crate::WireResponder>>,
    /// The subnet each connection's remote end sits in, captured when the
    /// connection forms, so the handshake can apply the anti-eclipse cap.
    peer_subnet: HashMap<PeerId, SubnetId>,
    pending_dials: HashMap<PeerId, oneshot::Sender<Result<NodeId>>>,
    pending_handshakes: HashMap<request_response::OutboundRequestId, PeerId>,
    pending_requests:
        HashMap<request_response::OutboundRequestId, oneshot::Sender<Result<Vec<u8>>>>,
    pending_provides: HashMap<kad::QueryId, oneshot::Sender<Result<()>>>,
    pending_provider_queries: HashMap<kad::QueryId, ProviderQuery>,
    listen_addrs: Arc<Mutex<Vec<String>>>,
    received: Arc<Mutex<Vec<Broadcast>>>,
    nonce_counter: AtomicU64,
}

impl Driver {
    /// Drive commands and swarm events until the handle is dropped.
    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => self.handle_command(command),
                    None => break,
                },
                event = self.swarm.select_next_some() => self.handle_event(event),
            }
        }
    }

    fn handle_command(&mut self, command: Command) {
        match command {
            Command::Dial { addr, reply } => self.start_dial(&addr, reply),
            Command::Request {
                peer,
                payload,
                reply,
            } => self.start_request(peer, payload, reply),
            Command::Broadcast {
                topic,
                payload,
                reply,
            } => {
                let outcome = self.publish(&topic, &payload);
                let _ = reply.send(outcome);
            }
            Command::Subscribe { topic, reply } => {
                let outcome = self
                    .swarm
                    .behaviour_mut()
                    .gossip
                    .subscribe(&IdentTopic::new(topic));
                let _ = reply.send(
                    outcome
                        .map(|_| ())
                        .map_err(|e| ArgusError::NotReady(format!("gossip subscribe: {e}"))),
                );
            }
            Command::ProvideShard { shard, reply } => self.start_provide(shard, reply),
            Command::FindProviders { shard, reply } => self.start_find_providers(shard, reply),
            Command::Bootstrap { addr, reply } => {
                let outcome = addr
                    .parse::<Multiaddr>()
                    .map_err(|e| ArgusError::Codec(format!("invalid multiaddr: {addr}: {e}")))
                    .and_then(|multiaddr| {
                        self.swarm
                            .dial(multiaddr)
                            .map_err(|e| ArgusError::NotReady(format!("dial {addr}: {e}")))
                    });
                let _ = reply.send(outcome);
            }
            Command::PeerVerifiers { reply } => {
                let peer_to_node = self.peer_to_node.clone();
                let snapshot: Vec<(argus_core::ids::NodeId, Ed25519Verifier)> = self
                    .peer_verifiers
                    .iter()
                    .filter_map(|(peer, verifier)| {
                        peer_to_node.get(peer).map(|node| (*node, *verifier))
                    })
                    .collect();
                let _ = reply.send(snapshot);
            }
            Command::SetResponder { responder, reply } => {
                self.responder = Some(responder);
                let _ = reply.send(Ok(()));
            }
        }
    }

    /// Announce the local node as a provider of `shard` in the DHT.
    fn start_provide(&mut self, shard: ShardId, reply: oneshot::Sender<Result<()>>) {
        match self
            .swarm
            .behaviour_mut()
            .kad
            .start_providing(shard_record_key(shard))
        {
            Ok(query_id) => {
                self.pending_provides.insert(query_id, reply);
            }
            Err(error) => {
                let _ = reply.send(Err(ArgusError::NotReady(format!(
                    "kad start_providing: {error}"
                ))));
            }
        }
    }

    /// Start a DHT lookup for the holders of `shard`; the reply completes when
    /// the query finishes (see [`Driver::on_kad_event`]).
    fn start_find_providers(
        &mut self,
        shard: ShardId,
        reply: oneshot::Sender<Result<Vec<NodeId>>>,
    ) {
        let query_id = self
            .swarm
            .behaviour_mut()
            .kad
            .get_providers(shard_record_key(shard));
        self.pending_provider_queries.insert(
            query_id,
            ProviderQuery {
                shard,
                found: BTreeSet::new(),
                reply,
            },
        );
    }

    fn start_dial(&mut self, addr: &str, reply: oneshot::Sender<Result<NodeId>>) {
        let Ok(multiaddr) = addr.parse::<Multiaddr>() else {
            let _ = reply.send(Err(ArgusError::Codec(format!("invalid multiaddr: {addr}"))));
            return;
        };
        let Some(peer) = peer_id_of(&multiaddr) else {
            let _ = reply.send(Err(ArgusError::Codec(format!(
                "dial address needs a /p2p/<peerid> suffix: {addr}"
            ))));
            return;
        };
        // Already authenticated? Answer from the directory.
        if let Some(node) = self.peer_to_node.get(&peer).copied() {
            let _ = reply.send(Ok(node));
            return;
        }
        if let Err(error) = self.swarm.dial(multiaddr) {
            let _ = reply.send(Err(ArgusError::NotReady(format!("dial {addr}: {error}"))));
            return;
        }
        // If the peer is already connected, no `ConnectionEstablished` will
        // arrive, so start the handshake now; otherwise it begins on connect.
        if self.swarm.is_connected(&peer) {
            self.begin_handshake(peer);
        }
        self.pending_dials.insert(peer, reply);
    }

    fn start_request(
        &mut self,
        peer: NodeId,
        payload: Vec<u8>,
        reply: oneshot::Sender<Result<Vec<u8>>>,
    ) {
        let peer_id = self
            .node_to_peer
            .lock()
            .ok()
            .and_then(|map| map.get(&peer).copied());
        let Some(peer_id) = peer_id else {
            let _ = reply.send(Err(ArgusError::UnknownPeer(peer)));
            return;
        };
        let request_id = self
            .swarm
            .behaviour_mut()
            .wire
            .send_request(&peer_id, payload);
        self.pending_requests.insert(request_id, reply);
    }

    fn publish(&mut self, topic: &str, payload: &[u8]) -> Result<()> {
        let topic = IdentTopic::new(topic);
        let _ = self.swarm.behaviour_mut().gossip.subscribe(&topic);
        self.swarm
            .behaviour_mut()
            .gossip
            .publish(topic, payload.to_vec())
            .map(|_| ())
            .map_err(|e| ArgusError::NotReady(format!("gossip publish: {e}")))
    }

    /// Send our signed handshake to `peer` as the first `request-response`
    /// exchange on the handshake protocol.
    fn begin_handshake(&mut self, peer: PeerId) {
        let bytes = self.our_handshake(peer);
        let request_id = self
            .swarm
            .behaviour_mut()
            .handshake
            .send_request(&peer, bytes);
        self.pending_handshakes.insert(request_id, peer);
    }

    /// Build our handshake for a connection to `peer`, bound to that connection.
    fn our_handshake(&self, peer: PeerId) -> Vec<u8> {
        let local = *self.swarm.local_peer_id();
        let binding = connection_binding(&local, &peer);
        let nonce = self.fresh_nonce(&local, &peer);
        Handshake::create(&self.signer, self.network_id, nonce, binding)
            .to_bytes()
            .to_vec()
    }

    /// Verify a peer's handshake against the network we expect and this
    /// connection; on success, record the `PeerId` ↔ `NodeId` binding.
    fn verify_peer_handshake(&mut self, peer: PeerId, bytes: &[u8]) -> Result<NodeId> {
        let handshake = Handshake::from_bytes(bytes)?;
        // The swarm gate first: a peer on a different network never gets its
        // signature checked, let alone a single byte of payload (`verify_handshake`).
        self.discovery.verify_handshake(handshake.network_id)?;
        let local = *self.swarm.local_peer_id();
        handshake.verify(self.network_id, connection_binding(&local, &peer))?;
        let node = handshake.node_id();
        // Anti-eclipse admission: refuse a peer whose subnet is already
        // saturated, or the peer set is full. A refusal fails the handshake, so
        // the caller drops the connection — the peer never becomes trusted.
        let subnet = self.peer_subnet.get(&peer).copied();
        match self.discovery.admit(node, subnet) {
            Admit::Added | Admit::Known => {}
            Admit::SubnetFull | Admit::Full => {
                return Err(ArgusError::NotReady(format!(
                    "peer {peer} refused by the diversity policy"
                )));
            }
        }
        self.peer_to_node.insert(peer, node);
        if let Some(verifier) = Ed25519Verifier::from_bytes(&handshake.public_key) {
            self.peer_verifiers.insert(peer, verifier);
        }
        if let Ok(mut map) = self.node_to_peer.lock() {
            map.insert(node, peer);
        }
        Ok(node)
    }

    fn fresh_nonce(&self, local: &PeerId, remote: &PeerId) -> [u8; 32] {
        let counter = self.nonce_counter.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut buf = Vec::with_capacity(8 + 8 + 32 + 32);
        buf.extend_from_slice(&nanos.to_le_bytes());
        buf.extend_from_slice(&counter.to_le_bytes());
        buf.extend_from_slice(&local.to_bytes());
        buf.extend_from_slice(&remote.to_bytes());
        Hash::of(&buf).0
    }

    fn handle_event(&mut self, event: SwarmEvent<BehaviourEvent>) {
        match event {
            SwarmEvent::NewListenAddr { address, .. } => {
                let addr = address.to_string();
                if let Ok(mut addrs) = self.listen_addrs.lock() {
                    if !addrs.contains(&addr) {
                        addrs.push(addr);
                    }
                }
            }
            SwarmEvent::ConnectionEstablished {
                peer_id, endpoint, ..
            } => {
                if let Some(subnet) = subnet_from_multiaddr(endpoint.get_remote_address()) {
                    self.peer_subnet.insert(peer_id, subnet);
                }
                self.begin_handshake(peer_id);
            }
            SwarmEvent::ConnectionClosed { peer_id, .. } => {
                // Keep the DHT routing table in lockstep with our peer set: a
                // peer we evicted (or that was refused by the diversity cap)
                // must not stay routable in Kademlia.
                self.swarm.behaviour_mut().kad.remove_peer(&peer_id);
                self.peer_subnet.remove(&peer_id);
                self.peer_verifiers.remove(&peer_id);
                if let Some(node) = self.peer_to_node.remove(&peer_id) {
                    // Eviction frees the peer's slot and its subnet count, so a
                    // more diverse peer can take its place.
                    self.discovery.disconnect(node);
                    if let Ok(mut map) = self.node_to_peer.lock() {
                        map.remove(&node);
                    }
                }
                if let Some(reply) = self.pending_dials.remove(&peer_id) {
                    let _ = reply.send(Err(ArgusError::NotReady(format!(
                        "connection to {peer_id} closed before the handshake completed"
                    ))));
                }
            }
            SwarmEvent::Behaviour(BehaviourEvent::Handshake(event)) => match event {
                request_response::Event::Message { peer, message } => {
                    self.on_handshake_message(peer, message);
                }
                request_response::Event::OutboundFailure { peer, .. } => {
                    if let Some(reply) = self.pending_dials.remove(&peer) {
                        let _ = reply.send(Err(ArgusError::NotReady(format!(
                            "handshake to {peer} failed"
                        ))));
                    }
                }
                _ => {}
            },
            SwarmEvent::Behaviour(BehaviourEvent::Wire(event)) => match event {
                request_response::Event::Message { peer, message } => {
                    self.on_wire_message(peer, message);
                }
                request_response::Event::OutboundFailure {
                    request_id, error, ..
                } => {
                    if let Some(reply) = self.pending_requests.remove(&request_id) {
                        let _ = reply.send(Err(ArgusError::NotReady(format!(
                            "request failed: {error}"
                        ))));
                    }
                }
                _ => {}
            },
            SwarmEvent::Behaviour(BehaviourEvent::Gossip(gossipsub::Event::Message {
                message,
                ..
            })) => {
                if let Ok(mut sink) = self.received.lock() {
                    sink.push((message.topic.to_string(), message.data));
                }
            }
            SwarmEvent::Behaviour(BehaviourEvent::Identify(
                libp2p::identify::Event::Received { peer_id, info, .. },
            )) => self.on_identify(peer_id, info),
            SwarmEvent::Behaviour(BehaviourEvent::Kad(event)) => self.on_kad_event(event),
            _ => {}
        }
    }

    /// Feed a peer's advertised listen addresses into the DHT routing table.
    ///
    /// Kademlia learns no addresses on its own; `identify` is libp2p's source of
    /// a connected peer's dialable addresses, so wiring it here is what lets the
    /// DHT reach peers beyond the first seeds.
    fn on_identify(&mut self, peer_id: PeerId, info: libp2p::identify::Info) {
        for addr in info.listen_addrs {
            self.swarm.behaviour_mut().kad.add_address(&peer_id, addr);
        }
    }

    /// Advance the discovery service from DHT query progress: record shard
    /// providers we can attribute to an authenticated peer, and answer the
    /// pending caller when a query finishes.
    fn on_kad_event(&mut self, event: kad::Event) {
        let kad::Event::OutboundQueryProgressed {
            id, result, step, ..
        } = event
        else {
            return;
        };
        match result {
            kad::QueryResult::StartProviding(result) => {
                if step.last {
                    if let Some(reply) = self.pending_provides.remove(&id) {
                        let _ = reply.send(result.map(|_| ()).map_err(|error| {
                            ArgusError::NotReady(format!("kad start_providing: {error}"))
                        }));
                    }
                }
            }
            kad::QueryResult::GetProviders(result) => {
                if let Ok(kad::GetProvidersOk::FoundProviders { providers, .. }) = result {
                    let Some(shard) = self.pending_provider_queries.get(&id).map(|q| q.shard)
                    else {
                        return;
                    };
                    for peer in providers {
                        if let Some(node) = self.peer_to_node.get(&peer).copied() {
                            self.discovery.learn_provider(shard, node);
                            if let Some(query) = self.pending_provider_queries.get_mut(&id) {
                                query.found.insert(node);
                            }
                        }
                    }
                }
                if step.last {
                    if let Some(query) = self.pending_provider_queries.remove(&id) {
                        let _ = query.reply.send(Ok(query.found.into_iter().collect()));
                    }
                }
            }
            _ => {}
        }
    }

    fn on_handshake_message(
        &mut self,
        peer: PeerId,
        message: request_response::Message<Vec<u8>, Vec<u8>>,
    ) {
        match message {
            request_response::Message::Request {
                request, channel, ..
            } => {
                // A peer dialed us: verify, then answer with our own preamble.
                if self.verify_peer_handshake(peer, &request).is_ok() {
                    let response = self.our_handshake(peer);
                    let _ = self
                        .swarm
                        .behaviour_mut()
                        .handshake
                        .send_response(channel, response);
                } else {
                    let _ = self.swarm.disconnect_peer_id(peer);
                }
            }
            request_response::Message::Response { response, .. } => {
                // A peer answered our preamble.
                if self.verify_peer_handshake(peer, &response).is_ok() {
                    if let Some(node) = self.peer_to_node.get(&peer).copied() {
                        if let Some(reply) = self.pending_dials.remove(&peer) {
                            let _ = reply.send(Ok(node));
                        }
                    }
                } else {
                    let _ = self.swarm.disconnect_peer_id(peer);
                    if let Some(reply) = self.pending_dials.remove(&peer) {
                        let _ = reply.send(Err(ArgusError::Handshake(
                            "peer handshake failed verification".to_owned(),
                        )));
                    }
                }
            }
        }
    }

    fn on_wire_message(
        &mut self,
        peer: PeerId,
        message: request_response::Message<Vec<u8>, Vec<u8>>,
    ) {
        match message {
            // Route an inbound payload to the node's responder. The responder
            // runs inline on the driver (the handlers are pure CPU work over the
            // local index), so the swarm briefly blocks on it — acceptable while
            // a response is a local lookup, and the exact seam a future revision
            // would move onto a worker pool.
            request_response::Message::Request {
                channel, request, ..
            } => {
                let response = self.answer_wire(peer, &request);
                let _ = self
                    .swarm
                    .behaviour_mut()
                    .wire
                    .send_response(channel, response);
            }
            request_response::Message::Response {
                request_id,
                response,
            } => {
                if let Some(reply) = self.pending_requests.remove(&request_id) {
                    let _ = reply.send(Ok(response));
                }
            }
        }
    }

    /// Produce the reply for an inbound wire request: the installed responder's
    /// answer, or an empty frame when no responder is installed or the peer is
    /// not yet authenticated (so the requester's `request` future still resolves).
    fn answer_wire(&self, peer: PeerId, request: &[u8]) -> Vec<u8> {
        let (Some(responder), Some(node)) = (
            self.responder.as_ref(),
            self.peer_to_node.get(&peer).copied(),
        ) else {
            return Vec::new();
        };
        responder.respond(&WireRequest {
            peer: node,
            peer_key: self.peer_verifiers.get(&peer).copied(),
            payload: request,
        })
    }
}

/// Extract the `/p2p/<peerid>` component of a multiaddr, if present.
fn peer_id_of(addr: &Multiaddr) -> Option<PeerId> {
    addr.iter().find_map(|protocol| match protocol {
        libp2p::multiaddr::Protocol::P2p(peer) => Some(peer),
        _ => None,
    })
}

/// The anti-eclipse [`SubnetId`] a peer's address falls in: the IPv4 `/24` or
/// IPv6 `/48` prefix of its IP component. Two peers in one prefix are treated as
/// one operator. Returns `None` when the address carries no IP (an unresolved
/// `/dnsaddr/…`), leaving the peer subject only to the global peer cap.
fn subnet_from_multiaddr(addr: &Multiaddr) -> Option<SubnetId> {
    addr.iter().find_map(|protocol| match protocol {
        libp2p::multiaddr::Protocol::Ip4(ip) => {
            let octets = ip.octets();
            // Zero the host byte: group by the /24 prefix.
            Some(SubnetId(u64::from(u32::from_be_bytes([
                octets[0], octets[1], octets[2], 0,
            ]))))
        }
        libp2p::multiaddr::Protocol::Ip6(ip) => {
            let octets = ip.octets();
            let mut prefix = [0u8; 8];
            prefix[..6].copy_from_slice(&octets[..6]);
            // Group by the /48 prefix (the leading six bytes).
            Some(SubnetId(u64::from_be_bytes(prefix)))
        }
        _ => None,
    })
}

/// The DHT key a shard's provider records live under: a domain-separated,
/// big-endian encoding of the shard id, so `ShardId(7)` on every node maps to
/// the same key (and never collides with another record class).
fn shard_record_key(shard: ShardId) -> kad::RecordKey {
    let mut key = Vec::with_capacity(SHARD_KEY_DOMAIN.len() + 2);
    key.extend_from_slice(SHARD_KEY_DOMAIN);
    key.extend_from_slice(&shard.0.to_be_bytes());
    kad::RecordKey::new(&key)
}

/// A binding both ends of a connection compute identically: the hash of the
/// ordered pair of the two libp2p `PeerId`s.
fn connection_binding(local: &PeerId, remote: &PeerId) -> [u8; 32] {
    let (mut a, mut b) = (local.to_bytes(), remote.to_bytes());
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    let mut buf = Vec::with_capacity(BINDING_DOMAIN.len() + a.len() + b.len());
    buf.extend_from_slice(BINDING_DOMAIN);
    buf.extend_from_slice(&a);
    buf.extend_from_slice(&b);
    Hash::of(&buf).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genesis::GenesisSpec;

    fn config(seed: u8) -> Libp2pConfig {
        Libp2pConfig {
            network_id: GenesisSpec::local("devnet").network_id,
            identity_seed: [seed; 32],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 8,
        }
    }

    /// A network config on the given network id, so a test can put the dialers
    /// and the hub on the same genesis spec (a different id refuses the handshake
    /// as a network mismatch before the diversity cap is reached).
    fn config_on(seed: u8, network_id: NetworkId) -> Libp2pConfig {
        Libp2pConfig {
            network_id,
            identity_seed: [seed; 32],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 8,
        }
    }

    /// The DHT store caps are enforced by libp2p-kad's `MemoryStore` when built
    /// with the project's config: a record past `max_records` is refused, and so
    /// is a third provider for one key past `max_providers_per_key`.
    #[test]
    fn the_dht_store_caps_are_enforced() {
        use libp2p::kad::store::RecordStore;
        use libp2p::kad::{ProviderRecord, Record, RecordKey};

        let local = Keypair::ed25519_from_bytes([7u8; 32])
            .unwrap()
            .public()
            .to_peer_id();
        let mk_peer = |b: u8| {
            Keypair::ed25519_from_bytes([b; 32])
                .unwrap()
                .public()
                .to_peer_id()
        };
        // A record key from 32 distinct bytes.
        let key = |b: u8| RecordKey::new(&[b; 32]);

        // --- total record cap (max_records = 2) ---
        let mut s = MemoryStore::with_config(local, dht_store_config_small_caps());
        assert!(
            s.put(Record {
                key: key(1),
                value: vec![1u8; 8],
                publisher: None,
                expires: None
            })
            .is_ok()
        );
        assert!(
            s.put(Record {
                key: key(2),
                value: vec![2u8; 8],
                publisher: None,
                expires: None
            })
            .is_ok()
        );
        assert!(
            s.put(Record {
                key: key(3),
                value: vec![3u8; 8],
                publisher: None,
                expires: None
            })
            .is_err(),
            "a 3rd record must be refused at max_records=2"
        );

        // --- providers per key cap (max_providers_per_key = 2) ---
        let pk = key(4);
        let mut sp = MemoryStore::with_config(
            local,
            MemoryStoreConfig {
                max_records: 1024,
                max_value_bytes: 64 * 1024,
                max_providers_per_key: 2,
                max_provided_keys: 1024,
            },
        );
        assert!(
            sp.add_provider(ProviderRecord {
                key: pk.clone(),
                provider: mk_peer(11),
                expires: None,
                addresses: vec![]
            })
            .is_ok()
        );
        assert!(
            sp.add_provider(ProviderRecord {
                key: pk.clone(),
                provider: mk_peer(12),
                expires: None,
                addresses: vec![]
            })
            .is_ok()
        );
        // A 3rd provider is *ignored* (silently dropped) when the per-key list is
        // full — that is the Sybil mitigation — so it must not be stored.
        assert!(
            sp.add_provider(ProviderRecord {
                key: pk.clone(),
                provider: mk_peer(13),
                expires: None,
                addresses: vec![]
            })
            .is_ok()
        );
        assert_eq!(
            sp.providers(&pk).len(),
            2,
            "a 3rd provider for a full key must be dropped, not stored"
        );
    }

    /// A tiny store config for the cap-enforcement test (2 records / 2 providers
    /// per key), independent of the production caps.
    fn dht_store_config_small_caps() -> MemoryStoreConfig {
        MemoryStoreConfig {
            max_records: 2,
            max_value_bytes: 64 * 1024,
            max_providers_per_key: 2,
            max_provided_keys: 2,
        }
    }

    /// Poll until the node reports a listen address, or give up.
    async fn wait_for_listen(net: &Libp2pNetwork) -> String {
        for _ in 0..200 {
            if let Some(addr) = net.listen_addresses().into_iter().next() {
                return addr;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("node never reported a listen address");
    }

    /// Poll until `net` has received `payload` on `topic`, or give up.
    async fn wait_for_broadcast(net: &Libp2pNetwork, topic: &str, payload: &[u8]) -> bool {
        for _ in 0..100 {
            if net
                .received_broadcasts()
                .iter()
                .any(|(t, data)| t == topic && data.as_slice() == payload)
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// Poll until `net` has authenticated `want` as a peer, or give up.
    async fn wait_for_peer(net: &Libp2pNetwork, want: NodeId) -> bool {
        for _ in 0..200 {
            if net.peers().contains(&want) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// Wait until `net` no longer lists `want` among its peers, or give up.
    async fn wait_until_gone(net: &Libp2pNetwork, gone: NodeId) -> bool {
        for _ in 0..200 {
            if !net.peers().contains(&gone) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// Query the DHT for `shard`'s holders until `want` appears, or give up.
    async fn wait_for_providers(net: &Libp2pNetwork, shard: ShardId, want: NodeId) -> bool {
        for _ in 0..60 {
            if let Ok(found) = net.find_shard_providers(shard).await {
                if found.contains(&want) {
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    #[tokio::test]
    async fn two_nodes_handshake_and_exchange_over_quic() {
        let alice = Libp2pNetwork::new(config(1)).await.expect("alice");
        let bob = Libp2pNetwork::new(config(2)).await.expect("bob");

        let bob_addr = wait_for_listen(&bob).await;
        let dial_addr = format!("{bob_addr}/p2p/{}", bob.local_peer_id());

        // dial authenticates: we learn bob's *Argus* NodeId from the handshake.
        let learned = alice.dial(&dial_addr).await.expect("dial bob");
        assert_eq!(learned, bob.node_id());
        assert!(alice.peers().contains(&learned));

        // request/response round-trips on the wire protocol.
        let reply = alice.request(learned, b"ping").await.expect("request");
        assert!(reply.is_empty());

        // gossipsub: bob subscribes, alice broadcasts, bob receives it.
        let topic = "argus/snapshots";
        bob.subscribe(topic).await.expect("bob subscribes");
        alice.subscribe(topic).await.expect("alice subscribes");
        // Give the mesh a moment to form on both ends before publishing.
        tokio::time::sleep(Duration::from_millis(500)).await;
        alice.broadcast(topic, b"commit").await.expect("broadcast");
        assert!(
            wait_for_broadcast(&bob, topic, b"commit").await,
            "bob never received the broadcast"
        );
    }

    #[tokio::test]
    async fn a_foreign_network_is_rejected_during_the_handshake() {
        let alice = Libp2pNetwork::new(Libp2pConfig {
            network_id: GenesisSpec::local("net-a").network_id,
            identity_seed: [3; 32],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 8,
        })
        .await
        .expect("alice");
        let bob = Libp2pNetwork::new(Libp2pConfig {
            network_id: GenesisSpec::local("net-b").network_id,
            identity_seed: [4; 32],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 8,
        })
        .await
        .expect("bob");

        let bob_addr = wait_for_listen(&bob).await;
        let dial_addr = format!("{bob_addr}/p2p/{}", bob.local_peer_id());

        // The handshake gate drops the connection: dial never yields an id.
        assert!(alice.dial(&dial_addr).await.is_err());
    }

    #[tokio::test]
    async fn a_seed_without_a_peer_id_can_be_dialed() {
        let alice = Libp2pNetwork::new(config(9)).await.expect("alice");
        let bob = Libp2pNetwork::new(config(10)).await.expect("bob");

        // A raw listen address carries no `/p2p/<peerid>` suffix — exactly the
        // shape of a hardcoded or DNS-resolved seed.
        let alice_addr = wait_for_listen(&alice).await;
        assert!(!alice_addr.contains("/p2p/"));

        bob.bootstrap(&alice_addr).await.expect("bootstrap seed");
        assert!(
            wait_for_peer(&bob, alice.node_id()).await,
            "bob never authenticated alice from a suffix-less seed"
        );
    }

    #[tokio::test]
    async fn a_peer_verifier_snapshot_reports_the_handshaked_peer_key() {
        let alice = Libp2pNetwork::new(config(21)).await.expect("alice");
        let bob = Libp2pNetwork::new(config(22)).await.expect("bob");

        // Bob dials alice, as the other two-node tests do, so both sides finish
        // the handshake and record each other's key.
        let alice_addr = wait_for_listen(&alice).await;
        let dial_addr = format!("{alice_addr}/p2p/{}", alice.local_peer_id());
        let alice_node = bob.dial(&dial_addr).await.expect("bob dials alice");
        assert!(
            wait_for_peer(&bob, alice_node).await,
            "bob never authenticated alice"
        );

        // Once the handshake completes, the snapshot carries the peer's real key.
        let snapshot = alice.peer_verifier_snapshot().await.expect("snapshot");
        assert!(
            snapshot.iter().any(|(id, _)| *id == bob.node_id()),
            "the peer snapshot carries bob's verified key, got {:?}",
            snapshot.iter().map(|(id, _)| *id).collect::<Vec<_>>()
        );

        // The verifier in the snapshot actually checks a bob-signed message over
        // alice's digest, so it is bob's real key and not a stand-in.
        if let Some((id, verifier)) = snapshot.iter().find(|(id, _)| *id == bob.node_id()) {
            use argus_core::crypto::Signer;
            let msg = b"committee digest";
            let sig = Ed25519Signer::from_seed(&[22; 32]).sign(msg);
            assert!(
                verifier.verify(msg, &sig),
                "the snapshot verifier checks bob's signature"
            );
            assert_eq!(*id, bob.node_id());
        }
    }

    #[tokio::test]
    async fn a_shard_resolves_to_its_provider_over_the_dht() {
        let alice = Libp2pNetwork::new(config(11)).await.expect("alice");
        let bob = Libp2pNetwork::new(config(12)).await.expect("bob");

        // Bob dials alice, learning her NodeId and seeding both routing tables.
        let alice_addr = wait_for_listen(&alice).await;
        let dial_addr = format!("{alice_addr}/p2p/{}", alice.local_peer_id());
        let alice_node = bob.dial(&dial_addr).await.expect("bob dials alice");
        assert!(wait_for_peer(&bob, alice_node).await);

        // Alice announces she holds shard 7.
        alice
            .provide_shard(ShardId(7))
            .await
            .expect("provide shard");

        // Bob resolves "who holds shard 7?" through the DHT.
        assert!(
            wait_for_providers(&bob, ShardId(7), alice_node).await,
            "bob never resolved shard 7 to alice"
        );
    }

    #[test]
    fn subnet_is_derived_from_the_address_prefix() {
        let a: Multiaddr = "/ip4/127.0.0.1/udp/4001/quic-v1".parse().expect("addr a");
        let b: Multiaddr = "/ip4/127.0.0.9/udp/4001/quic-v1".parse().expect("addr b");
        let c: Multiaddr = "/ip4/127.0.1.1/udp/4001/quic-v1".parse().expect("addr c");

        // Same /24 → same subnet; a different /24 → a different one.
        assert_eq!(subnet_from_multiaddr(&a), subnet_from_multiaddr(&b));
        assert_ne!(subnet_from_multiaddr(&a), subnet_from_multiaddr(&c));
        assert_eq!(subnet_from_multiaddr(&a), Some(SubnetId(0x7f00_0000)));

        // An address with no IP component is un-bucketed.
        let dns: Multiaddr = "/dns4/seed.argus.network/udp/4001/quic-v1"
            .parse()
            .expect("dns addr");
        assert_eq!(subnet_from_multiaddr(&dns), None);

        let v6a: Multiaddr = "/ip6/2001:db8:1::1/udp/4001/quic-v1".parse().expect("v6 a");
        let v6b: Multiaddr = "/ip6/2001:db8:1::ff/udp/4001/quic-v1"
            .parse()
            .expect("v6 b");
        assert_eq!(subnet_from_multiaddr(&v6a), subnet_from_multiaddr(&v6b));
    }

    #[tokio::test]
    async fn a_closed_connection_is_removed_from_the_peer_set() {
        // Dial a peer, wait for it to be admitted, then drop the dialer so the
        // connection closes. The hub must evict it from its peer set (and the
        // routing table must not keep it).
        let hub = Libp2pNetwork::new(config(0xd1)).await.expect("hub");
        let hub_addr = wait_for_listen(&hub).await;
        let dialer = Libp2pNetwork::new(config(0xd2)).await.expect("dialer");
        let dial_addr = format!("{hub_addr}/p2p/{}", hub.local_peer_id());
        let dialer_node = dialer.node_id();
        assert!(dialer.dial(&dial_addr).await.is_ok(), "dial ok");
        assert!(
            wait_for_peer(&hub, dialer_node).await,
            "hub never admitted the dialer"
        );

        // Drop the dialer: its connections close and it evicts the hub.
        drop(dialer);
        let gone = wait_until_gone(&hub, dialer_node).await;
        assert!(gone, "hub still holds the dialer after it closed");
    }

    #[tokio::test]
    async fn the_diversity_cap_refuses_an_eclipse_over_the_wire() {
        // Every 127.0.0.1 test node shares the 127.0.0.0/24 subnet. The hub here
        // admits only **one** peer per subnet, so the second dialer must be
        // refused — the anti-eclipse rule, exercised over the real QUIC wire.
        let hub = Libp2pNetwork::new(Libp2pConfig {
            network_id: GenesisSpec::local("eclipse").network_id,
            identity_seed: [0xa1; 32],
            listen: vec!["/ip4/127.0.0.1/udp/0/quic-v1".to_owned()],
            max_peers_per_subnet: 1,
        })
        .await
        .expect("hub");
        let hub_addr = wait_for_listen(&hub).await;
        let dial_addr = format!("{hub_addr}/p2p/{}", hub.local_peer_id());

        // The dialers must be on the hub's network: a different network id
        // refuses the handshake as a mismatch before the diversity cap runs.
        let dialer_network = GenesisSpec::local("eclipse").network_id;
        let first = Libp2pNetwork::new(config_on(0xb1, dialer_network))
            .await
            .expect("first");
        let second = Libp2pNetwork::new(config_on(0xb2, dialer_network))
            .await
            .expect("second");

        // The first peer in the subnet is admitted and held. A first dial can
        // race the hub's listener backlog, so retry a few times.
        let mut first_dial_ok = false;
        for _ in 0..50 {
            if first.dial(&dial_addr).await.is_ok() {
                first_dial_ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(first_dial_ok, "first peer admitted");
        assert!(
            wait_for_peer(&hub, first.node_id()).await,
            "hub never admitted the first peer"
        );

        // The second peer from the *same* subnet is refused. Its dial may fail
        // outright or race the hub's teardown, so the durable assertion is that
        // the hub never counts it as a peer.
        let _ = second.dial(&dial_addr).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !hub.peers().contains(&second.node_id()),
            "the hub admitted a second peer from a saturated subnet"
        );
        // Eviction must not have dropped the admitted peer.
        assert!(
            hub.peers().contains(&first.node_id()),
            "the hub lost its first peer"
        );
    }
}
