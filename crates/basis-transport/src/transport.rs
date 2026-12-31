use crate::allowlist::AllowList;
use crate::avatar_hosting::{self, Hosting};
use crate::bee::KeyMaker;
use crate::bundle_queue::{BundleQueue, Bundling};
use crate::connect_guard::{self, ConnectGuard};
use crate::content_keys;
use crate::inbound::Inbound;
use crate::moderation::BanStore;
use crate::mutes::MuteStore;
use crate::path_mtu::{self, PathMtu};
use crate::peer_ids::PeerIds;
use crate::reliable::{Fragments, Receiver, RoundTrip, Sender};
use crate::storage::{self, Storage};
use crate::traffic::Traffic;
use basis_avatar::repack;
use basis_clock::Instant;
use basis_config::ServerConfig;
use basis_health::{HealthConfig, HealthStats};
use basis_logging::{debug, error, info, warn};
use basis_protocol::*;
use basis_wire::{Reader, Writer};
use ed25519_dalek::{Signature, Verifier};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod admin;
mod avatars;
mod clips;
mod events;
mod hosting;
mod images;
mod library;
mod login;
mod logs;
mod objects;
mod preloads;
mod relays;
mod saved;
mod screen_share;
mod storing;

use login::HEADLESS_DISALLOWED;
use relays::{RELIABLE_ORDERED, UNRELIABLE};

const PROP_UNRELIABLE: u8 = 0;
const PROP_CHANNELED: u8 = 1;
const PROP_NAT_MESSAGE: u8 = 16;
const PROP_COMPACT_MERGED: u8 = 18;
const PROP_CONNECT_COOKIE: u8 = 19;
const PROP_ACK: u8 = 2;
const PROP_PING: u8 = 3;
const PROP_PONG: u8 = 4;
const PROP_CONNECT_REQUEST: u8 = 5;
const PROP_CONNECT_ACCEPT: u8 = 6;
const PROP_DISCONNECT: u8 = 7;
const PROP_MTU_CHECK: u8 = 9;
const PROP_MTU_OK: u8 = 10;
const PROP_MERGED: u8 = 12;
const PROP_SHUTDOWN_OK: u8 = 13;
const PROP_PEER_NOT_FOUND: u8 = 14;
const PROP_INVALID_PROTOCOL: u8 = 15;
const PROP_EMPTY: u8 = 17;

const PROTOCOL_ID: i32 = 14;
const RX_BUFFER_BYTES: usize = 65535;
const CHANNELED_HEADER: usize = 4;
const UNRELIABLE_HEADER: usize = 2;
const FRAGMENT_HEADER: usize = 6;
/// C# `NetworkIntervalPoll`: how often resends, pings and timeouts are looked at.
const UPDATE_INTERVAL: Duration = Duration::from_millis(15);

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn refill_info_tokens(tokens: f64, last: Instant, now: Instant) -> f64 {
    (tokens + now.duration_since(last).as_secs_f64() * 100.0).min(200.0)
}

fn auth_timeout_ms(configured: u64, population: usize) -> u64 {
    let extra = (population as u64).saturating_mul(12).min(45_000);
    configured.max(1).saturating_add(extra)
}

/// What players may only do so often, each counted on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Limit {
    Chat,
    Typing,
    Grab,
    PuckMove,
    PuckState,
    PermissionQuery,
    AvatarChange,
    Ownership,
    LoadResource,
    AvatarRate,
    TalkMode,
    MuteState,
    Shutter,
    Countdown,
    CrashReport,
}

impl Limit {
    /// How often per second, and how often in a row. `None` if there is no limit.
    fn rate(self, c: &ServerConfig) -> Option<(f32, f32)> {
        let configured = |rate: f32, burst: i32| {
            (rate > 0.0 || burst > 0).then(|| (rate.max(0.0), burst.max(1) as f32))
        };
        match self {
            Self::Chat => Some((2.0, 6.0)),
            Self::Typing => Some((2.0, 8.0)),
            Self::Grab => Some((8.0, 16.0)),
            Self::PuckMove => Some((40.0, 60.0)),
            Self::PuckState => Some((10.0, 20.0)),
            Self::PermissionQuery => Some((10.0, 60.0)),
            Self::AvatarChange => configured(c.avatar_changes_per_second, c.avatar_change_burst),
            Self::Ownership => {
                configured(c.ownership_requests_per_second, c.ownership_request_burst)
            }
            Self::LoadResource => configured(c.load_resources_per_second, c.load_resource_burst),
            Self::AvatarRate | Self::TalkMode | Self::MuteState => {
                configured(c.state_changes_per_second, c.state_change_burst)
            }
            Self::Shutter | Self::Countdown => {
                configured(c.camera_events_per_second, c.camera_event_burst)
            }
            Self::CrashReport => configured(c.crash_reports_per_second, c.crash_report_burst),
        }
    }
}

struct TokenBucket {
    tokens: f32,
    refilled: Instant,
}

impl TokenBucket {
    fn new(burst: f32) -> Self {
        Self {
            tokens: burst,
            refilled: Instant::now(),
        }
    }

    fn try_consume(&mut self, rate: f32, burst: f32, now: Instant) -> bool {
        let elapsed = now.duration_since(self.refilled).as_secs_f32();
        self.refilled = now;
        self.tokens = (self.tokens + elapsed * rate).min(burst);
        let enough = self.tokens >= 1.0;
        if enough {
            self.tokens -= 1.0;
        }
        enough
    }
}

/// Messages a client may send that make no sense before it is told, and before it is dropped.
const ERRORS_BEFORE_WARNING: u32 = 50;
const ERRORS_BEFORE_DISCONNECT: u32 = 500;

struct Peer {
    endpoint: SocketAddr,
    id: u16,
    connect_time: i64,
    /// What the client calls this connection.
    remote_id: i32,
    connected_at: Instant,
    last_seen: Instant,
    connection_num: u8,
    /// Has been let in; until then only the login itself is handled.
    authenticated: bool,
    /// The DID is proven, not just claimed. Without identity checks nobody is, and nobody has
    /// any permissions.
    verified: bool,
    /// Position in the order of admission; the oldest session of a DID makes room for a new one.
    admitted: u64,
    preauth_drops: u32,
    errors: u32,
    did: String,
    /// Protocol version of the client.
    version: u16,
    metadata: ClientMetadata,
    capabilities: u8,
    /// C# `ClientAvatarChangeMessage`, for players who join later.
    avatar_change: Vec<u8>,
    position: Option<[f32; 3]>,
    /// What the login signature must cover.
    transcript: Option<Vec<u8>>,
    inbound_cipher: Option<basis_crypto::PacketCipher>,
    /// A sealed packet has arrived, so the client has the key and seals everything.
    inbound_proven: bool,
    /// Who hears this player, as last reported by them. Nobody until they have.
    voice_recipients: Vec<u16>,
    /// Ids of the plugin messages the client wants, once it has said so.
    subscribed: Option<Vec<u16>>,
    rates: HashMap<Limit, TokenBucket>,
    scene_egress: relays::Egress,
    avatar_egress: relays::Egress,
    image_egress: relays::Egress,
    /// What they shared is to stay when they leave.
    keeps_media: bool,
    /// Kicked or banned, so nothing of theirs stays.
    expelled: bool,
    /// Storage requests without an answer yet.
    storing: usize,
    next_fragment_id: u16,
    senders: HashMap<u8, Sender>,
    receivers: HashMap<u8, Receiver>,
    fragments: Fragments,
    round_trip: RoundTrip,
    path: PathMtu,
}

impl Peer {
    fn new(
        endpoint: SocketAddr,
        id: u16,
        connect_time: i64,
        connection_num: u8,
        c: &ServerConfig,
    ) -> Self {
        let now = Instant::now();
        Self {
            endpoint,
            id,
            connect_time,
            remote_id: 0,
            connected_at: now,
            last_seen: now,
            connection_num,
            authenticated: false,
            verified: false,
            admitted: 0,
            preauth_drops: 0,
            errors: 0,
            did: String::new(),
            version: 0,
            metadata: ClientMetadata::default(),
            capabilities: 0,
            avatar_change: vec![0; 4 + BODY_FIT_BYTES],
            position: None,
            transcript: None,
            inbound_cipher: None,
            inbound_proven: false,
            voice_recipients: Vec::new(),
            subscribed: None,
            rates: HashMap::new(),
            scene_egress: Default::default(),
            avatar_egress: Default::default(),
            image_egress: Default::default(),
            keeps_media: false,
            expelled: false,
            storing: 0,
            next_fragment_id: 0,
            senders: HashMap::new(),
            receivers: HashMap::new(),
            fragments: Fragments::default(),
            round_trip: RoundTrip::new(now),
            path: PathMtu::new(c, now),
        }
    }

    /// What the client's encryption adds to its answer to a probe.
    fn sealing(&self) -> usize {
        if self.inbound_proven {
            basis_crypto::PACKET_OVERHEAD
        } else {
            0
        }
    }
}

/// Like C#, goes on without IPv6 if it cannot be had. An address given for IPv4 alone means just
/// that one.
fn bind_v6(c: &ServerConfig, port: u16) -> Option<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::net::Ipv6Addr;
    let ip = if c.override_addresses {
        c.ipv6_address.parse().unwrap_or_else(|_| {
            let given = &c.ipv6_address;
            warn!("Failed to parse IPv6 bind address '{given}', falling back to [::]");
            Ipv6Addr::UNSPECIFIED
        })
    } else if c.bind == "0.0.0.0" {
        Ipv6Addr::UNSPECIFIED
    } else {
        return None;
    };
    if !c.ipv6_enabled {
        return None;
    }
    let bind = || -> io::Result<UdpSocket> {
        let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_only_v6(true)?;
        socket.bind(&SocketAddr::from((ip, port)).into())?;
        Ok(socket.into())
    };
    match bind() {
        Ok(socket) => {
            info!("  IPv6 bind: [{ip}]");
            Some(socket)
        }
        Err(e) => {
            warn!("Not listening on IPv6: {e}");
            None
        }
    }
}

/// LiteNetLib's `NetPacket.Verify`: a known kind of packet, long enough to be one.
fn is_well_formed(data: &[u8]) -> bool {
    let Some(first) = data.first() else {
        return false;
    };
    let header = match first & 0x1F {
        PROP_UNRELIABLE => UNRELIABLE_HEADER,
        PROP_CHANNELED | PROP_ACK => CHANNELED_HEADER,
        PROP_PING => 3,
        PROP_PONG => 11,
        PROP_CONNECT_REQUEST => 18,
        PROP_CONNECT_ACCEPT => 15,
        PROP_DISCONNECT => 9,
        PROP_CONNECT_COOKIE => 9 + connect_guard::COOKIE_BYTES,
        kind if kind > PROP_CONNECT_COOKIE => return false,
        _ => 1,
    };
    let fragment = if first & 0x80 == 0 {
        0
    } else {
        FRAGMENT_HEADER
    };
    data.len() >= header + fragment
}

/// Size of a probe, which it states at both ends, if it arrived whole.
fn probe_size(data: &[u8]) -> Option<usize> {
    let size = (data.len() as u32).to_le_bytes();
    let whole = (path_mtu::SMALLEST..=path_mtu::LARGEST).contains(&data.len())
        && data[1..5] == size
        && data.ends_with(&size);
    whole.then_some(data.len())
}

/// As a limit in bytes; zero or less means none.
fn megabytes(count: i32) -> usize {
    match count {
        1.. => count as usize * 1024 * 1024,
        _ => usize::MAX,
    }
}

fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn parse_admins_xml(content: &str) -> HashSet<String> {
    let mut admins = HashSet::new();
    for chunk in content.split("<string>").skip(1) {
        if let Some(end) = chunk.find("</string>") {
            let value = chunk[..end].trim();
            if !value.is_empty() {
                admins.insert(value.to_string());
            }
        }
    }
    admins
}

/// The folder of the program, where C# keeps its data.
fn base_dir() -> PathBuf {
    let program = std::env::current_exe().ok();
    program
        .and_then(|path| path.parent().map(PathBuf::from))
        .unwrap_or_else(|| ".".into())
}

/// A file next to config.xml. One an earlier version left in the working directory is used on.
fn data_file(config: &ServerConfig, name: &str) -> PathBuf {
    let folder = std::path::Path::new(&config.config_path).parent();
    let own = folder.unwrap_or(std::path::Path::new("")).join(name);
    if own.exists() {
        return own;
    }
    ["config", "Configuration"]
        .iter()
        .map(|legacy| std::path::Path::new(legacy).join(name))
        .find(|path| path.exists())
        .unwrap_or(own)
}

fn limit_repeated_lines(config: &ServerConfig) {
    let seconds = config.repeated_log_interval_seconds.max(0) as u64;
    basis_logging::set_repeat_interval(Duration::from_secs(seconds));
}

fn load_admins(config: &ServerConfig) -> HashSet<String> {
    if !config.has_file_support {
        return HashSet::new();
    }
    let path = data_file(config, "admins.xml");
    if let Ok(content) = std::fs::read_to_string(&path) {
        return parse_admins_xml(&content);
    }
    info!("Creating a new admin list...");
    let empty = "<?xml version=\"1.0\"?>\n<ArrayOfString>\n</ArrayOfString>\n";
    crate::xml::write(&path, empty);
    HashSet::new()
}

/// C# `BasisBanList`, a list the operator edits; only used in the BanList mode.
fn load_ban_list(config: &ServerConfig) -> HashSet<String> {
    if !config.has_file_support {
        return HashSet::new();
    }
    let text = std::fs::read_to_string(data_file(config, "BasisBanList.txt"));
    let text = text.unwrap_or_default();
    let ids = text.lines().map(str::trim).filter(|id| !id.is_empty());
    ids.map(str::to_string).collect()
}

/// Loads permissions.xml and adds the C# built-in groups to it. They are what give `admin` its
/// `*` node and `default` the resource-load nodes, so a file that only names the admin works too.
fn load_permissions(config: &ServerConfig) -> (basis_permissions::PermissionStore, PathBuf) {
    let path = data_file(config, "permissions.xml");
    if config.has_file_support && path.exists() {
        match basis_permissions::PermissionStore::load(&path) {
            Ok(mut store) => {
                store.ensure_defaults();
                return (store, path);
            }
            Err(e) => warn!("Failed to load {}: {e}", path.display()),
        }
    }
    (basis_permissions::PermissionStore::with_defaults(), path)
}

fn load_blocked_words(config: &ServerConfig) -> Vec<String> {
    if !config.has_file_support {
        return Vec::new();
    }
    let path = data_file(config, "chat_word_filter.txt");
    let words: Vec<String> = match std::fs::read_to_string(&path) {
        Ok(content) => content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect(),
        Err(_) => {
            let defaults = basis_protocol::wordfilter::default_file_contents();
            crate::xml::write(&path, &defaults);
            info!("Created default chat word filter file: {}", path.display());
            basis_protocol::wordfilter::default_words_vec()
        }
    };
    info!(
        "Loaded {} words into chat filter (using homoglyph + trigram detection)",
        words.len()
    );
    words
}

/// A connection the server has ended, until the client confirms it.
struct Closing {
    packet: Vec<u8>,
    connect_time: i64,
    repeat_at: Instant,
    until: Instant,
}

/// How often a disconnect is repeated.
const CLOSING_INTERVAL: Duration = Duration::from_millis(300);

pub struct Server {
    socket: UdpSocket,
    /// The same port for IPv6, if this machine has it.
    socket_v6: Option<UdpSocket>,
    /// Also holds the current state of every lock and limit an admin can change.
    config: ServerConfig,
    peers: HashMap<SocketAddr, Peer>,
    peer_ids: PeerIds,
    connect_guard: ConnectGuard,
    closing: HashMap<SocketAddr, Closing>,
    admissions: u64,
    // Rights and moderation.
    permissions: basis_permissions::PermissionStore,
    permissions_file: PathBuf,
    allowlist: AllowList,
    ban_list: HashSet<String>,
    /// Who may come back while the server is closed to everybody else.
    rejoin: Option<HashSet<String>>,
    bans: BanStore,
    mutes: MuteStore,
    blocked_words: Vec<String>,
    crash_seen: HashMap<String, HashSet<u64>>,
    // Settings that last until the server stops.
    headless_audio_off: bool,
    opus_packet_loss: u8,
    opus_frame_duration: u8,
    opus_global_bitrate: i32,
    opus_user_bitrates: HashMap<u16, i32>,
    announce_mode: HashSet<u16>,
    shout_mode: HashSet<u16>,
    /// Players everybody sees in full quality.
    full_quality: HashSet<u16>,
    // What is in the instance.
    movements: HashMap<u16, avatars::Movement>,
    next_poses: Instant,
    bundle_queue: BundleQueue,
    cameras: HashMap<u16, relays::Camera>,
    spheres: HashMap<String, relays::Sphere>,
    resources: HashMap<String, Resource>,
    sync_loads: HashMap<String, preloads::SyncLoad>,
    predownloads: preloads::Predownloads,
    /// Where objects that outlive a restart are, and the file of each.
    saved_folder: Option<PathBuf>,
    saved_files: HashMap<String, PathBuf>,
    /// World switches waiting for their delay.
    delayed_worlds: Vec<(Instant, Resource)>,
    ownership: HashMap<String, u16>,
    net_ids: HashMap<String, u16>,
    net_id_counts: HashMap<String, usize>,
    library: Vec<ServerLibraryItem>,
    /// The library as clients get it, once somebody has asked.
    library_message: Option<Vec<u8>>,
    screens: HashMap<u16, screen_share::Session>,
    images: images::Images,
    clips: clips::Clips,
    hosting: Hosting,
    /// Players who can hand over avatars directly.
    direct_hosts: HashSet<u16>,
    /// Open requests for an avatar: who asks, whom, and for which one.
    share_asks: HashMap<(u16, u16, String), Instant>,
    storage: Option<Storage>,
    p2p: basis_p2p::Broker,
    content_keys: content_keys::ContentKeys,
    key_maker: KeyMaker,
    key_fetches: HashMap<u32, saved::KeyFetch>,
    /// What objects were loaded with. Clients only learn that the server has the keys.
    custody: HashMap<String, String>,
    traffic: Traffic,
    // Shared with the health endpoint, the REST API and basisctl.
    stats: Arc<HealthStats>,
    telemetry: basis_telemetry::Telemetry,
    visitors: Arc<AtomicUsize>,
    shown_peer_limit: Arc<AtomicUsize>,
    shown_name: Arc<Mutex<String>>,
    control: Option<basis_control::ControlServer>,
    control_players: Arc<Mutex<Vec<basis_control::ControlPlayer>>>,
    health_players: basis_health::Players,
    health_worlds: basis_health::Worlds,
    world_commands: basis_health::WorldCommands,
    info_last_seen: HashMap<IpAddr, Instant>,
    info_tokens: f64,
    info_last_refill: Instant,
    next_update: Instant,
    /// Test-only capture of outgoing datagrams, so unit tests do not need a real UDP path
    /// (some sandboxes forbid UDP send entirely, which otherwise fails layout tests).
    #[cfg(test)]
    test_outbox: Mutex<Vec<(SocketAddr, Vec<u8>)>>,
}

impl Server {
    pub fn bind(mut config: ServerConfig) -> io::Result<Self> {
        admin::sanitize(&mut config);
        limit_repeated_lines(&config);
        let addr = format!("{}:{}", config.bind, config.port);
        let socket = UdpSocket::bind(&addr)?;
        if let Err(e) = path_mtu::forbid_fragments(&socket) {
            warn!("Packets may be cut up on the way: {e}");
        }
        let socket_v6 = bind_v6(&config, socket.local_addr()?.port());
        let stats = Arc::new(HealthStats::new());
        let visitors = Arc::new(AtomicUsize::new(0));
        let shown_peer_limit = Arc::new(AtomicUsize::new(config.peer_limit));
        let shown_name = Arc::new(Mutex::new(config.server_name.clone()));
        let health_players = Arc::new(std::sync::Mutex::new(Vec::new()));
        let health_worlds = Arc::new(std::sync::Mutex::new(Vec::new()));
        let world_commands = Arc::new(std::sync::Mutex::new(Vec::new()));
        basis_health::start(
            HealthConfig {
                host: config.health_host.clone(),
                port: config.health_port,
                path: config.health_path.clone(),
                capacity: Arc::clone(&shown_peer_limit),
                enable_statistics: config.enable_statistics,
                version: PROTOCOL_VERSION.to_string(),
            },
            Arc::clone(&stats),
            Arc::clone(&visitors),
        );
        if config.api_enabled && !config.api_key.is_empty() {
            basis_health::api::start(
                &config.api_host,
                config.api_port,
                &config.api_key,
                basis_health::api::Control {
                    players: Arc::clone(&health_players),
                    worlds: Arc::clone(&health_worlds),
                    commands: Arc::clone(&world_commands),
                },
            )?;
        }
        let mut telemetry = basis_telemetry::Telemetry::new();
        telemetry.log_startup(&config, std::mem::size_of::<Peer>(), RX_BUFFER_BYTES);
        let admins = load_admins(&config);
        let admin_list: Vec<&str> = admins.iter().map(String::as_str).collect();
        info!("Loaded Admins {} {}", admins.len(), admin_list.join(", "));
        if config.use_auth_identity {
            info!("DidAuthIdentity initialized.");
        }
        info!("Listening on UDP port {}", config.port);
        info!("  IPv4 bind: {}", config.bind);
        info!("[P2P] Broker initialised.");
        info!("Server Worker Threads Booted");
        let library = library::load();
        info!("Default library loaded with {} item(s).", library.len());
        let control_players = Arc::new(Mutex::new(Vec::new()));
        let control = if config.control_socket {
            basis_control::default_path().and_then(|path| {
                basis_control::ControlServer::start(basis_control::ControlConfig {
                    path,
                    server_name: Arc::clone(&shown_name),
                    peer_limit: Arc::clone(&shown_peer_limit),
                    port: config.port,
                    protocol: PROTOCOL_VERSION,
                    players: Arc::clone(&control_players),
                    started: Instant::now(),
                })
            })
        } else {
            None
        };
        let (permissions, permissions_file) = load_permissions(&config);
        let saved = config.has_file_support;
        let file = |name| data_file(&config, name);
        let now = Instant::now();
        let mut server = Self {
            socket,
            socket_v6,
            peers: HashMap::new(),
            peer_ids: PeerIds::default(),
            connect_guard: ConnectGuard::default(),
            closing: HashMap::new(),
            admissions: 0,
            permissions,
            permissions_file,
            allowlist: if saved {
                AllowList::load(&file("BasisAllowList.txt"))
            } else {
                AllowList::default()
            },
            ban_list: load_ban_list(&config),
            rejoin: None,
            bans: BanStore::load(&file("banned_players.xml")),
            mutes: MuteStore::load(&file("muted_players.xml")),
            blocked_words: load_blocked_words(&config),
            crash_seen: HashMap::new(),
            headless_audio_off: false,
            opus_packet_loss: 10,
            opus_frame_duration: Self::initial_frame_duration(&config),
            opus_global_bitrate: 0,
            opus_user_bitrates: HashMap::new(),
            announce_mode: HashSet::new(),
            shout_mode: HashSet::new(),
            full_quality: HashSet::new(),
            movements: HashMap::new(),
            next_poses: now,
            bundle_queue: BundleQueue::default(),
            cameras: HashMap::new(),
            spheres: HashMap::new(),
            resources: HashMap::new(),
            sync_loads: HashMap::new(),
            predownloads: Default::default(),
            saved_folder: Some(saved::default_folder()),
            saved_files: HashMap::new(),
            delayed_worlds: Vec::new(),
            ownership: HashMap::new(),
            net_ids: HashMap::new(),
            net_id_counts: HashMap::new(),
            library,
            library_message: None,
            screens: HashMap::new(),
            images: Default::default(),
            clips: Default::default(),
            hosting: Hosting::default(),
            direct_hosts: HashSet::new(),
            share_asks: HashMap::new(),
            storage: storing::open(&config),
            p2p: basis_p2p::Broker::default(),
            content_keys: Default::default(),
            key_maker: KeyMaker::default(),
            key_fetches: HashMap::new(),
            custody: HashMap::new(),
            traffic: Traffic::default(),
            stats,
            telemetry,
            visitors,
            shown_peer_limit,
            shown_name,
            control,
            control_players,
            health_players,
            health_worlds,
            world_commands,
            info_last_seen: HashMap::new(),
            info_tokens: 200.0,
            info_last_refill: now,
            next_update: now,
            config,
            #[cfg(test)]
            test_outbox: Mutex::new(Vec::new()),
        };
        if !server.config.initial_world_url.is_empty() {
            let c = &server.config;
            let (url, password) = (&c.initial_world_url, &c.initial_world_password);
            let world = Resource::by_server("world-initial", url, password, true, 0);
            server.load_resource(world, content_keys::SERVER);
        }
        server.load_saved_resources();
        Ok(server)
    }

    fn open_inbound(&mut self, addr: SocketAddr, datagram: &mut Vec<u8>) -> bool {
        let Some(peer) = self.peers.get_mut(&addr) else {
            return true;
        };
        let Some(cipher) = peer.inbound_cipher.as_mut() else {
            return true;
        };
        if cipher.open(datagram) {
            peer.inbound_proven = true;
            return true;
        }
        // C# `BasisPeerCipherLayer`: the client seals nothing before it has the challenge. Until
        // then its connection retries and acks must get through, or one lost packet ends the login.
        match datagram.first().map(|header| header & 0x1F) {
            None | Some(PROP_UNRELIABLE | PROP_CHANNELED | PROP_MERGED | PROP_COMPACT_MERGED) => {
                false
            }
            Some(PROP_SHUTDOWN_OK) => true,
            Some(_) => !peer.inbound_proven,
        }
    }

    fn reap_stale_peers(&mut self) {
        let now = Instant::now();
        let timeout = Duration::from_millis(self.config.disconnect_timeout_ms.max(0) as u64);
        let most = megabytes(self.config.max_queued_reliable_megabytes);
        let stale: Vec<(SocketAddr, u16)> = self
            .peers
            .values()
            .filter(|peer| {
                let queued: usize = peer.senders.values().map(Sender::queued_bytes).sum();
                peer.authenticated
                    && (now.duration_since(peer.last_seen) > timeout
                        || peer.fragments.exceeded()
                        || queued > most)
            })
            .map(|peer| (peer.endpoint, peer.id))
            .collect();
        for (addr, _) in stale {
            self.remove_peer(addr);
        }
    }

    /// Takes a peer out of the table and forgets everything stored under its id, which another
    /// player may get later. Every removal goes through here.
    fn take_peer(&mut self, addr: SocketAddr) -> Option<Peer> {
        let peer = self.peers.remove(&addr)?;
        let id = peer.id;
        self.visitors.fetch_sub(1, Ordering::Relaxed);
        self.peer_ids.release(id, Instant::now());
        self.announce_mode.remove(&id);
        self.shout_mode.remove(&id);
        self.full_quality.remove(&id);
        self.opus_user_bitrates.remove(&id);
        self.movements.remove(&id);
        for movement in self.movements.values_mut() {
            movement.forget(id);
        }
        for other in self.peers.values_mut() {
            other.voice_recipients.retain(|hearer| *hearer != id);
        }
        if let Ok(mut players) = self.control_players.lock() {
            players.retain(|player| player.id != id);
        }
        if let Ok(mut players) = self.health_players.lock() {
            players.retain(|player| player.net_id != id);
        }
        Some(peer)
    }

    /// C# `HandlePeerDisconnected`: ends a session and tells the others.
    fn remove_peer(&mut self, addr: SocketAddr) {
        let Some(peer) = self.take_peer(addr) else {
            return;
        };
        let id = peer.id;
        if !peer.authenticated {
            info!(
                "Peer {id} was not in AuthenticatedPeers (likely rejected before auth completed)."
            );
            return;
        }
        info!("Peer removed: {id}");
        let signals = self.p2p.remove_peer(id);
        self.send_signals(signals);
        let keeps = self.config.keep_shared_media_on_leave || peer.keeps_media;
        let heir = self.heir().filter(|_| keeps && !peer.expelled);
        self.leave_images(id, heir);
        self.leave_clips(id, heir);
        self.leave_hosting(id);
        self.content_keys.remove_peer(id);
        self.flush_keys();
        self.leave_screens(id);
        if let Some(storage) = self.storage.as_ref().filter(|_| peer.verified) {
            storage.forget(&peer.did);
        }
        self.release_player_relays(id);
        self.release_player_objects(&peer.did, id);
        self.broadcast_reliable_all(DISCONNECTION_CHANNEL, &id.to_le_bytes());
        info!("Player {id} removed and cleaned up.");
    }

    /// Who inherits what a leaver had: whoever has been here longest.
    fn heir(&self) -> Option<u16> {
        let here = self.peers.values().filter(|peer| peer.authenticated);
        here.min_by_key(|peer| peer.admitted).map(|peer| peer.id)
    }

    /// C# `RejectWithReason(NetPeer)`: disconnects a peer that had been accepted.
    fn disconnect_peer(&mut self, addr: SocketAddr, reason: &str) {
        let Some(peer) = self.peers.get(&addr) else {
            return;
        };
        self.send_disconnect(addr, peer.connection_num, peer.connect_time, reason);
        error!("Rejected after accept with reason: {reason}");
        self.remove_peer(addr);
    }

    fn reap_auth_timeouts(&mut self) {
        let timeout = Duration::from_millis(auth_timeout_ms(
            self.config.auth_validation_timeout_ms,
            self.peers.len(),
        ));
        let now = Instant::now();
        let expired: Vec<(SocketAddr, String)> = self
            .peers
            .values()
            .filter(|p| !p.authenticated && now.duration_since(p.connected_at) >= timeout)
            .map(|p| (p.endpoint, p.did.clone()))
            .collect();
        for (addr, did) in expired {
            info!("Authentication timeout for {did}.");
            self.disconnect_peer(addr, "Authentication timeout");
        }
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn run(&mut self) -> io::Result<()> {
        let mut sockets = vec![self.socket.try_clone()?];
        if let Some(socket) = &self.socket_v6 {
            sockets.push(socket.try_clone()?);
        }
        let mut inbound = Inbound::start(sockets)?;
        loop {
            let iteration = Instant::now();
            if self
                .control
                .as_ref()
                .is_some_and(basis_control::ControlServer::shutdown_requested)
            {
                self.say_goodbye();
                return Ok(());
            }
            if iteration >= self.next_update {
                self.next_update = iteration + UPDATE_INTERVAL;
                self.update_peers(iteration);
                self.update_cameras(iteration);
                self.expire_spheres(iteration);
                self.reap_stale_peers();
                self.repeat_disconnects(iteration);
                self.update_downloads(iteration);
                self.update_keys(iteration);
                self.update_images(iteration);
                self.update_clips(iteration);
                self.flush_hosting();
                self.update_storage(iteration);
            }
            self.update_avatars(iteration);
            self.reap_auth_timeouts();
            self.flush_world_commands();
            let before_receive = Instant::now();
            let received = inbound.next(UPDATE_INTERVAL);
            let after_receive = Instant::now();
            if let Some((mut datagram, addr)) = received? {
                self.stats.rx_packets.fetch_add(1, Ordering::Relaxed);
                self.stats
                    .rx_bytes
                    .fetch_add(datagram.len() as u64, Ordering::Relaxed);
                if self.open_inbound(addr, &mut datagram) {
                    if let Err(e) = self.handle_datagram(&datagram, addr) {
                        debug!("packet from {addr} rejected: {e}");
                    }
                }
            }
            let finished = Instant::now();
            self.telemetry.record_iteration(
                (before_receive - iteration) + (finished - after_receive),
                after_receive - before_receive,
            );
            if self.telemetry.due() {
                self.report_telemetry();
            }
        }
    }

    /// Without this, clients would wait for the server until they give up.
    fn say_goodbye(&mut self) {
        let peers = self.peers.values();
        let peers: Vec<_> = peers
            .map(|peer| (peer.endpoint, peer.connection_num, peer.connect_time))
            .collect();
        for (addr, number, time) in peers {
            self.send_disconnect_payload(addr, number, time, &[]);
        }
    }

    fn report_telemetry(&mut self) {
        let online = self
            .peers
            .values()
            .filter(|peer| peer.authenticated)
            .count();
        let reliable_queue = self
            .peers
            .values()
            .flat_map(|peer| peer.senders.values())
            .map(Sender::len)
            .sum();
        let sent = std::mem::take(&mut self.bundle_queue.totals);
        self.telemetry.record_bundles(
            sent.bundles,
            sent.bundled_messages,
            sent.raw_bytes,
            sent.wire_bytes,
            sent.single_messages,
        );
        let failures = self.stats.send_failures.swap(0, Ordering::Relaxed);
        self.telemetry.record_send_failures(failures);
        self.telemetry.report(basis_telemetry::Counters {
            online,
            peer_limit: self.config.peer_limit,
            pending_auth: self.peers.len() - online,
            reliable_queue,
            rx_packets: self.stats.rx_packets.load(Ordering::Relaxed),
            tx_packets: self.stats.tx_packets.load(Ordering::Relaxed),
            rx_bytes: self.stats.rx_bytes.load(Ordering::Relaxed),
            tx_bytes: self.stats.tx_bytes.load(Ordering::Relaxed),
        });
    }

    fn now_ticks() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64 / 100)
            .unwrap_or(0)
    }

    fn handle_datagram(&mut self, data: &[u8], addr: SocketAddr) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let unconnected = data.len() >= 2 && (data[0] & 0x1F) == 8;
        let info_payload = if unconnected { &data[1..] } else { data };
        if info_payload.len() >= 8
            && u32::from_le_bytes([
                info_payload[0],
                info_payload[1],
                info_payload[2],
                info_payload[3],
            ]) == SERVER_INFO_QUERY_MAGIC
        {
            return self.handle_server_info(info_payload, unconnected, addr);
        }
        if !is_well_formed(data) {
            return Ok(());
        }
        let property = data[0] & 0x1F;
        let conn = (data[0] >> 5) & 0x03;

        if property == PROP_NAT_MESSAGE {
            // From a socket of its own, so from no address we know.
            let prediction = self.config.nat_port_prediction.clamp(0, 255) as u8;
            if self.config.nat_punch_enabled {
                for (to, message) in self.p2p.introduce(addr, &data[1..], prediction) {
                    self.send_raw(&[&[PROP_NAT_MESSAGE][..], &message].concat(), to);
                }
            }
            return Ok(());
        }

        if property == PROP_CONNECT_REQUEST {
            return self.handle_connect_request(data, addr, conn);
        }

        if !self.peers.contains_key(&addr) {
            self.handle_stranger(property, data, addr);
            return Ok(());
        }

        if let Some(peer) = self.peers.get_mut(&addr) {
            peer.last_seen = Instant::now();
        }
        let peer_conn = self.peers[&addr].connection_num;
        if conn != peer_conn {
            debug!("connection number mismatch from {addr}: {conn} != {peer_conn}");
            return Ok(());
        }

        match property {
            PROP_UNRELIABLE => {
                if data.len() < 2 {
                    return Ok(());
                }
                let channel = data[1];
                self.dispatch_app(addr, channel, &data[2..], UNRELIABLE);
            }
            PROP_CHANNELED => self.handle_channeled(addr, data),
            PROP_ACK => self.handle_ack(addr, data),
            PROP_PING => self.handle_ping(addr, data),
            PROP_PONG => {
                if let (Some(peer), true) = (self.peers.get_mut(&addr), data.len() >= 3) {
                    let sequence = u16::from_le_bytes([data[1], data[2]]);
                    peer.round_trip.pong(sequence, Instant::now());
                }
            }
            PROP_DISCONNECT => {
                let time = self.peers[&addr].connect_time.to_le_bytes();
                if data.get(1..9) == Some(&time[..]) {
                    self.remove_peer(addr);
                    self.send_raw(&[PROP_SHUTDOWN_OK], addr);
                }
            }
            PROP_COMPACT_MERGED => self.handle_compact_merged(addr, data),
            PROP_MERGED => self.handle_merged(addr, data),
            PROP_MTU_CHECK => self.handle_mtu_check(addr, data),
            PROP_MTU_OK => {
                if let (Some(size), Some(peer)) = (probe_size(data), self.peers.get_mut(&addr)) {
                    peer.path.confirm(size, peer.sealing());
                }
            }
            PROP_SHUTDOWN_OK => {}
            PROP_PEER_NOT_FOUND => self.handle_peer_not_found(addr, data),
            other => debug!("unhandled property {other} from {addr}"),
        }
        Ok(())
    }

    /// A packet from an address no player has.
    fn handle_stranger(&mut self, property: u8, data: &[u8], addr: SocketAddr) {
        match property {
            PROP_SHUTDOWN_OK if self.closing.remove(&addr).is_some() => {}
            // The client repeats it until it hears this.
            PROP_DISCONNECT => self.send_raw(&[PROP_SHUTDOWN_OK], addr),
            _ if self.closing.contains_key(&addr) => {}
            // LiteNetLib also answers two bytes. That is what this answer is, so two servers could be
            // made to send it to each other forever.
            PROP_PEER_NOT_FOUND if data.len() > 2 => {
                if !self.move_peer(data, addr) {
                    self.send_raw(&[PROP_PEER_NOT_FOUND, 1], addr);
                }
            }
            // Either the connection is over, or the player has a new address and will say so.
            PROP_UNRELIABLE | PROP_CHANNELED | PROP_ACK | PROP_PING | PROP_PONG
            | PROP_MTU_CHECK | PROP_MTU_OK | PROP_MERGED | PROP_COMPACT_MERGED
            | PROP_SHUTDOWN_OK | PROP_EMPTY => self.send_raw(&[PROP_PEER_NOT_FOUND], addr),
            _ => {}
        }
    }

    /// A player whose address changed, say from Wi-Fi to mobile, names the connection it had. Where
    /// logins are signed, only a client that has proven to hold the key can be moved.
    fn move_peer(&mut self, data: &[u8], addr: SocketAddr) -> bool {
        if data.len() != 15 {
            return false;
        }
        let mut r = Reader::new(&data[1..]);
        let (Ok(connect_time), Ok(conn), Ok(changed), Ok(id)) =
            (r.get_i64(), r.get_u8(), r.get_u8(), r.get_i32())
        else {
            return false;
        };
        let known = self.peers.values().find(|peer| {
            i32::from(peer.id) == id
                && peer.connect_time == connect_time
                && peer.connection_num == conn
        });
        let Some(known) = known.filter(|_| changed == 1 && self.config.allow_address_change) else {
            return false;
        };
        if known.inbound_cipher.is_none() || known.inbound_proven {
            let former = known.endpoint;
            if let Some(mut peer) = self.peers.remove(&former) {
                peer.endpoint = addr;
                peer.path.reset(&self.config);
                self.peers.insert(addr, peer);
            }
        }
        true
    }

    /// The other side does not know this connection. It is asked once more, in case only the
    /// address is new to it.
    fn handle_peer_not_found(&mut self, addr: SocketAddr, data: &[u8]) {
        let Some(peer) = self.peers.get_mut(&addr) else {
            return;
        };
        match data {
            [_] => {
                peer.path.reset(&self.config);
                let time = peer.connect_time.to_le_bytes();
                let id = peer.remote_id.to_le_bytes();
                let head = [PROP_PEER_NOT_FOUND];
                let packet = [&head[..], &time, &[peer.connection_num, 1], &id].concat();
                self.send_raw(&packet, addr);
            }
            [_, 1] => self.remove_peer(addr),
            _ => {}
        }
    }

    /// The client tries whether larger packets get through; one that did is sent back.
    fn handle_mtu_check(&mut self, addr: SocketAddr, data: &[u8]) {
        if probe_size(data).is_none() {
            return;
        }
        if let Some(peer) = self.peers.get_mut(&addr) {
            peer.path.heard_probe();
        }
        let mut answer = data.to_vec();
        answer[0] = answer[0] & 0xE0 | PROP_MTU_OK;
        self.send_raw(&answer, addr);
    }

    fn handle_server_info(
        &mut self,
        data: &[u8],
        wrapped: bool,
        addr: SocketAddr,
    ) -> Result<(), String> {
        if data.len() < SERVER_INFO_MIN_REQUEST_BYTES {
            return Ok(());
        }
        let now = Instant::now();
        if let Some(previous) = self.info_last_seen.get(&addr.ip()) {
            if now.duration_since(*previous) < Duration::from_millis(500) {
                return Ok(());
            }
        }
        if self.info_last_seen.len() > 4096 {
            self.info_last_seen.clear();
        }
        self.info_last_seen.insert(addr.ip(), now);
        self.info_tokens = refill_info_tokens(self.info_tokens, self.info_last_refill, now);
        self.info_last_refill = now;
        if self.info_tokens < 1.0 {
            return Ok(());
        }
        self.info_tokens -= 1.0;

        let nonce = u16::from_le_bytes([data[6], data[7]]);
        let online = self.peers.values().filter(|p| p.authenticated).count();
        let mut w = Writer::with_capacity(385);
        if wrapped {
            w.put_u8(8);
        }
        w.put_u32(SERVER_INFO_RESPONSE_MAGIC);
        w.put_u16(SERVER_INFO_PROTOCOL_VERSION);
        w.put_u16(nonce);
        w.put_u16(online.min(u16::MAX as usize) as u16);
        w.put_u16(self.config.peer_limit.min(u16::MAX as usize) as u16);
        w.put_string(&dotnet::truncate(
            &self.config.server_name,
            SERVER_INFO_NAME_MAX,
        ));
        w.put_string(&dotnet::truncate(
            &self.config.server_motd,
            SERVER_INFO_MOTD_MAX,
        ));
        self.send_raw(w.as_slice(), addr);
        Ok(())
    }

    fn handle_channeled(&mut self, addr: SocketAddr, data: &[u8]) {
        if data.len() < CHANNELED_HEADER {
            return;
        }
        let seq = u16::from_le_bytes([data[1], data[2]]);
        let channel_id = data[3];
        let now = Instant::now();
        let Some(peer) = self.peers.get_mut(&addr) else {
            return;
        };
        let received = peer
            .receivers
            .entry(channel_id)
            .or_insert_with(|| Receiver::new(channel_id))
            .receive(seq, data);
        let messages: Vec<Vec<u8>> = received
            .deliver
            .iter()
            .filter_map(|packet| peer.fragments.accept(packet, now))
            .collect();
        if let Some((sequence, bits)) = received.ack {
            self.send_ack(addr, sequence, channel_id, &bits);
        }
        // Whoever fails to log in is gone after that; the rest is then ignored.
        for message in messages {
            self.dispatch_app(addr, channel_id / 4, &message, channel_id % 4);
        }
    }

    /// C# `BasisNetworkMessageProcessor`.
    fn dispatch_app(&mut self, addr: SocketAddr, channel: u8, payload: &[u8], delivery: u8) {
        let Some(peer) = self.peers.get_mut(&addr) else {
            return;
        };
        self.traffic.receive(channel, payload.len());
        // Until the login is verified the peer's DID is only a claim, so nothing but the login
        // itself may reach a handler.
        if !peer.authenticated && channel != AUTH_IDENTITY_CHANNEL {
            peer.preauth_drops = peer.preauth_drops.saturating_add(1);
            let count = peer.preauth_drops;
            if count <= 5 || count % 100 == 0 {
                error!(
                    "Pre-auth message on channel {channel} from peer {} before authentication (error #{count}).",
                    peer.id
                );
            }
            return;
        }
        let Err(problem) = self.handle_message(addr, channel, payload, delivery) else {
            return;
        };
        let Some(peer) = self.peers.get_mut(&addr) else {
            return;
        };
        peer.errors += 1;
        let (id, count) = (peer.id, peer.errors);
        if count <= 5 || count % 100 == 0 {
            error!("Bad message on channel {channel} from peer {id} (error #{count}): {problem}");
        }
        if count == ERRORS_BEFORE_WARNING {
            let warning = "The server has detected an issue with your client or connection. You may experience problems.";
            self.send_back(addr, warning);
        } else if count >= ERRORS_BEFORE_DISCONNECT {
            error!("Peer {id} exceeded {count} protocol errors; disconnecting.");
            let (number, time) = (peer.connection_num, peer.connect_time);
            self.send_disconnect_payload(addr, number, time, &[]);
            self.remove_peer(addr);
        }
    }

    /// The error says why a message could not be read, or that nobody handles it.
    fn handle_message(
        &mut self,
        addr: SocketAddr,
        channel: u8,
        payload: &[u8],
        delivery: u8,
    ) -> Result<(), String> {
        match channel {
            AUTH_IDENTITY_CHANNEL => self.handle_auth_response(addr, payload),
            VOICE_CHANNEL => return self.handle_voice(addr, payload),
            ANNOUNCE_VOICE_CHANNEL => return self.handle_announcement(addr, payload),
            AUDIO_RECIPIENTS_CHANNEL => self.handle_voice_recipients(addr, payload, false, false),
            AUDIO_RECIPIENTS_LARGE_CHANNEL => {
                self.handle_voice_recipients(addr, payload, true, false)
            }
            AUDIO_RECIPIENTS_INVERTED_CHANNEL => {
                self.handle_voice_recipients(addr, payload, false, true)
            }
            AUDIO_RECIPIENTS_INVERTED_LARGE_CHANNEL => {
                self.handle_voice_recipients(addr, payload, true, true)
            }
            AUDIO_RECIPIENTS_BITFIELD_CHANNEL => self.handle_voice_bitfield(addr, payload),
            PLAYER_AVATAR_HIGH_CHANNEL => self.handle_pose(addr, payload, false),
            PLAYER_AVATAR_HIGH_ADDITIONAL_CHANNEL => self.handle_pose(addr, payload, true),
            DELTA_AVATAR_CHANNEL => return self.handle_delta(addr, payload),
            AVATAR_CHANGE_CHANNEL => return self.handle_avatar_change(addr, payload),
            AVATAR_CHANNEL | DIRECT_AVATAR_CHANNEL => {
                let data = parse_avatar_data(payload)?;
                self.relay_avatar_data(addr, channel, &data, delivery);
            }
            SCENE_CHANNEL | DIRECT_SCENE_CHANNEL => {
                let data = parse_scene_data(payload)?;
                self.relay_scene(addr, channel, &data, delivery);
            }
            CHAT_CHANNEL => return self.handle_chat(addr, payload),
            EVENTS_CHANNEL => return self.handle_event(addr, payload),
            ADMIN_CHANNEL => return self.handle_admin_request(addr, payload),
            GET_CURRENT_OWNER_CHANNEL => return self.handle_ownership(addr, payload, false),
            CHANGE_CURRENT_OWNER_CHANNEL => return self.handle_ownership(addr, payload, true),
            REMOVE_CURRENT_OWNER_CHANNEL => return self.handle_release_ownership(addr, payload),
            NET_ID_ASSIGN_CHANNEL => return self.handle_net_id(addr, payload),
            LOAD_RESOURCE_CHANNEL => return self.handle_load_resource(addr, payload),
            UNLOAD_RESOURCE_CHANNEL => return self.handle_unload_resource(addr, payload),
            PRELOAD_READY_CHANNEL => return self.handle_preload_ready(addr, payload),
            MODIFY_RESOURCE_CHANNEL => return self.handle_modify_resource(addr, payload),
            CONTENT_SHARE_CHANNEL => return self.handle_content_share(addr, payload),
            CAMERA_STATE_CHANNEL => return self.handle_camera_state(addr, payload),
            CAMERA_POSITION_CHANNEL => return self.handle_camera_position(addr, payload),
            basis_p2p::P2P_CHANNEL => return self.handle_p2p(addr, payload),
            REGISTRY_CONTROL_CHANNEL => self.handle_registry(addr, payload),
            PLUGIN_RELIABLE_CHANNEL..=PLUGIN_UNRELIABLE_CHANNEL => {
                return self.handle_plugin_message(addr, payload)
            }
            STORAGE_CHANNEL => self.handle_storage(addr, payload),
            STATISTICS_CHANNEL => return self.handle_statistics(addr, payload),
            // Nothing on the server listens.
            SERVER_BOUND_CHANNEL => {}
            _ => return Err("unknown channel".into()),
        }
        Ok(())
    }

    // ---- players

    /// Everybody who has been let in, in the order of their ids.
    fn players(&self) -> Vec<(u16, SocketAddr)> {
        let peers = self.peers.values().filter(|peer| peer.authenticated);
        let mut players: Vec<_> = peers.map(|peer| (peer.id, peer.endpoint)).collect();
        players.sort_unstable();
        players
    }

    fn player(&self, id: u16) -> Option<SocketAddr> {
        let mut peers = self.peers.values();
        peers
            .find(|peer| peer.authenticated && peer.id == id)
            .map(|peer| peer.endpoint)
    }

    /// A connected player who proved to be `uuid`.
    fn session_of(&self, uuid: &str) -> Option<(u16, SocketAddr)> {
        let mut peers = self.peers.values();
        peers
            .find(|peer| peer.authenticated && peer.verified && peer.did == uuid)
            .map(|peer| (peer.id, peer.endpoint))
    }

    fn is_verified(&self, addr: SocketAddr) -> bool {
        self.peers.get(&addr).is_some_and(|peer| peer.verified)
    }

    /// Whether a player has a permission.
    fn may(&self, addr: SocketAddr, node: &str) -> bool {
        self.peers
            .get(&addr)
            .is_some_and(|peer| peer.verified && self.permissions.effective(&peer.did).has(node))
    }

    /// Counts one use against a rate limit; `false` if there have been too many.
    fn allowed(&mut self, addr: SocketAddr, limit: Limit) -> bool {
        let Some((rate, burst)) = limit.rate(&self.config) else {
            return true;
        };
        self.peers.get_mut(&addr).is_some_and(|peer| {
            let bucket = peer.rates.entry(limit);
            let bucket = bucket.or_insert_with(|| TokenBucket::new(burst));
            bucket.try_consume(rate, burst, Instant::now())
        })
    }

    // ---- packets

    fn handle_ping(&mut self, addr: SocketAddr, data: &[u8]) {
        if data.len() < 3 {
            return;
        }
        let seq = u16::from_le_bytes([data[1], data[2]]);
        let conn = self.peers[&addr].connection_num;
        let mut pkt = vec![0u8; 11];
        pkt[0] = PROP_PONG | (conn << 5);
        pkt[1..3].copy_from_slice(&seq.to_le_bytes());
        let ticks = Self::now_ticks() as u64;
        pkt[3..11].copy_from_slice(&ticks.to_le_bytes());
        self.send_raw(&pkt, addr);
    }

    fn handle_compact_merged(&mut self, addr: SocketAddr, data: &[u8]) {
        let mut pos = 1usize;
        while pos < data.len() {
            let tag = data[pos];
            pos += 1;
            let is_raw = tag & 0x40 != 0;
            let is_long = tag & 0x80 != 0;
            let channel = tag & 0x3F;
            let len = if is_long {
                if pos + 2 > data.len() {
                    break;
                }
                let v = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
                pos += 2;
                v
            } else {
                if pos >= data.len() {
                    break;
                }
                let v = data[pos] as usize;
                pos += 1;
                v
            };
            if pos + len > data.len() {
                break;
            }
            let payload = &data[pos..pos + len];
            pos += len;
            if is_raw {
                self.handle_inner_packet(addr, payload);
            } else {
                self.dispatch_app(addr, channel, payload, UNRELIABLE);
            }
        }
    }

    fn handle_merged(&mut self, addr: SocketAddr, data: &[u8]) {
        let mut pos = 1usize;
        while pos + 2 <= data.len() {
            let len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            if len == 0 || pos + len > data.len() {
                break;
            }
            let payload = &data[pos..pos + len];
            pos += len;
            self.handle_inner_packet(addr, payload);
        }
    }

    fn handle_inner_packet(&mut self, addr: SocketAddr, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let property = data[0] & 0x1F;
        match property {
            PROP_CHANNELED => self.handle_channeled(addr, data),
            PROP_UNRELIABLE => {
                if data.len() < 2 {
                    return;
                }
                let channel = data[1];
                self.dispatch_app(addr, channel, &data[2..], UNRELIABLE);
            }
            PROP_ACK => self.handle_ack(addr, data),
            _ => {}
        }
    }

    fn send_raw(&self, data: &[u8], addr: SocketAddr) {
        self.try_send(data, addr);
    }

    /// Whether the system took the packet.
    fn try_send(&self, data: &[u8], addr: SocketAddr) -> bool {
        #[cfg(test)]
        {
            self.test_outbox.lock().unwrap().push((addr, data.to_vec()));
        }
        #[cfg(not(test))]
        let socket = match &self.socket_v6 {
            Some(socket) if addr.is_ipv6() => socket,
            _ => &self.socket,
        };
        #[cfg(test)]
        let sent = true;
        #[cfg(not(test))]
        let sent = socket.send_to(data, addr);
        #[cfg(not(test))]
        if let Err(e) = &sent {
            // Reliable packets are repeated, and an address nobody answers from times out.
            debug!("sending to {addr} failed: {e}");
            self.stats.send_failures.fetch_add(1, Ordering::Relaxed);
        }
        self.stats.tx_packets.fetch_add(1, Ordering::Relaxed);
        self.stats
            .tx_bytes
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        #[cfg(not(test))]
        let sent = sent.is_ok();
        sent
    }

    fn send_connect_accept(&self, addr: SocketAddr, connect_time: i64, conn: u8, peer_id: u16) {
        let mut pkt = vec![0u8; 15];
        pkt[0] = PROP_CONNECT_ACCEPT | (conn << 5);
        pkt[1..9].copy_from_slice(&connect_time.to_le_bytes());
        pkt[9] = conn;
        pkt[10] = 0;
        pkt[11..15].copy_from_slice(&(peer_id as i32).to_le_bytes());
        self.send_raw(&pkt, addr);
    }

    fn send_disconnect(&mut self, addr: SocketAddr, conn: u8, connect_time: i64, reason: &str) {
        let mut payload = Writer::new();
        payload.put_string(reason);
        self.send_disconnect_payload(addr, conn, connect_time, payload.as_slice());
    }

    fn send_disconnect_payload(
        &mut self,
        addr: SocketAddr,
        conn: u8,
        connect_time: i64,
        payload: &[u8],
    ) {
        let mut w = Writer::new();
        w.put_u8(PROP_DISCONNECT | (conn << 5));
        w.put_i64(connect_time);
        w.put_bytes(payload);
        self.send_raw(w.as_slice(), addr);
        let linger = match self.config.shutdown_linger_ms {
            linger @ 1.. => linger,
            _ => self.config.disconnect_timeout_ms.max(0),
        };
        let now = Instant::now();
        let closing = Closing {
            packet: w.into_vec(),
            connect_time,
            repeat_at: now + CLOSING_INTERVAL,
            until: now + Duration::from_millis(linger as u64),
        };
        self.closing.insert(addr, closing);
    }

    fn repeat_disconnects(&mut self, now: Instant) {
        self.closing.retain(|_, closing| now < closing.until);
        let mut due = Vec::new();
        for (addr, closing) in &mut self.closing {
            if now >= closing.repeat_at {
                closing.repeat_at = now + CLOSING_INTERVAL;
                due.push((*addr, closing.packet.clone()));
            }
        }
        for (addr, packet) in due {
            self.send_raw(&packet, addr);
        }
    }

    /// Takes over changed limits for players who are already here.
    fn apply_transport_limits(&mut self) {
        let limit = megabytes(self.config.max_held_fragment_megabytes);
        for peer in self.peers.values_mut() {
            peer.fragments.limit = limit;
        }
    }

    fn handle_ack(&mut self, addr: SocketAddr, data: &[u8]) {
        if data.len() < CHANNELED_HEADER {
            return;
        }
        let sequence = u16::from_le_bytes([data[1], data[2]]);
        let channel_id = data[3];
        let Some(sender) = self
            .peers
            .get_mut(&addr)
            .and_then(|peer| peer.senders.get_mut(&channel_id))
        else {
            return;
        };
        sender.acknowledge(sequence, &data[CHANNELED_HEADER..]);
        for packet in sender.send_queued(Instant::now()) {
            self.send_raw(&packet, addr);
        }
    }

    /// Pings every peer, repeats what was not acknowledged in time and forgets stale fragments.
    fn update_peers(&mut self, now: Instant) {
        let mut packets = Vec::new();
        let mut probes = Vec::new();
        let mut resends = 0u64;
        let interval = Duration::from_millis(self.config.ping_interval_ms.max(0) as u64);
        for peer in self.peers.values_mut() {
            let addr = peer.endpoint;
            if let Some(sequence) = peer.round_trip.tick(now, interval) {
                let mut ping = vec![PROP_PING | (peer.connection_num << 5)];
                ping.extend_from_slice(&sequence.to_le_bytes());
                packets.push((ping, addr));
                peer.fragments.drop_stale(now);
            }
            if let Some(size) = peer.path.probe(now, peer.sealing()) {
                let mut probe = vec![0; size];
                probe[0] = PROP_MTU_CHECK | (peer.connection_num << 5);
                let stated = (size as u32).to_le_bytes();
                probe[1..5].copy_from_slice(&stated);
                probe[size - 4..].copy_from_slice(&stated);
                probes.push((probe, addr));
            }
            let delay = peer.round_trip.resend_delay();
            for sender in peer.senders.values_mut() {
                for packet in sender.resend(now, delay) {
                    resends += 1;
                    packets.push((packet, addr));
                }
            }
        }
        for (packet, addr) in packets {
            self.send_raw(&packet, addr);
        }
        for (probe, addr) in probes {
            if !self.try_send(&probe, addr) {
                if let Some(peer) = self.peers.get_mut(&addr) {
                    peer.path.give_up();
                }
            }
        }
        if resends > 0 {
            self.telemetry.record_reliable(resends, 0);
        }
    }

    fn send_ack(&self, addr: SocketAddr, sequence: u16, channel_id: u8, bits: &[u8]) {
        let conn = self.peers[&addr].connection_num;
        let mut pkt = Vec::with_capacity(CHANNELED_HEADER + bits.len());
        pkt.push(PROP_ACK | (conn << 5));
        pkt.extend_from_slice(&sequence.to_le_bytes());
        pkt.push(channel_id);
        pkt.extend_from_slice(bits);
        self.send_raw(&pkt, addr);
    }

    fn send_unreliable(&mut self, addr: SocketAddr, channel: u8, payload: &[u8]) {
        let Some(conn) = self.peers.get(&addr).map(|peer| peer.connection_num) else {
            return;
        };
        self.traffic.send(channel, payload.len());
        let mut pkt = Vec::with_capacity(payload.len() + UNRELIABLE_HEADER);
        pkt.push(PROP_UNRELIABLE | (conn << 5));
        pkt.push(channel);
        pkt.extend_from_slice(payload);
        self.send_raw(&pkt, addr);
    }

    fn send_reliable(&mut self, addr: SocketAddr, channel: u8, payload: &[u8]) {
        self.send_as(addr, channel, payload, RELIABLE_ORDERED);
    }

    /// Sends with any of LiteNetLib's delivery methods.
    fn send_as(&mut self, addr: SocketAddr, channel: u8, payload: &[u8], delivery: u8) {
        if delivery == UNRELIABLE {
            let largest = self.peers.get(&addr).map_or(0, |peer| peer.path.size());
            if payload.len() + UNRELIABLE_HEADER <= largest {
                self.send_unreliable(addr, channel, payload);
            }
        } else if let Err(e) = self.send_ordered(addr, channel, payload, delivery) {
            debug!("message on channel {channel} to {addr} not sent: {e}");
        }
    }

    fn broadcast_reliable_all(&mut self, channel: u8, payload: &[u8]) {
        for (_, addr) in self.players() {
            self.send_reliable(addr, channel, payload);
        }
    }

    fn broadcast_except(&mut self, from: SocketAddr, channel: u8, payload: &[u8]) {
        self.broadcast_as(from, channel, payload, RELIABLE_ORDERED);
    }

    /// Sends to everybody but `from`.
    fn broadcast_as(&mut self, from: SocketAddr, channel: u8, payload: &[u8], delivery: u8) {
        for (_, addr) in self.players() {
            if addr != from {
                self.send_as(addr, channel, payload, delivery);
            }
        }
    }

    fn send_ordered(
        &mut self,
        addr: SocketAddr,
        channel: u8,
        payload: &[u8],
        ordering: u8,
    ) -> Result<(), String> {
        let peer = self.peers.get_mut(&addr).ok_or("peer vanished")?;
        self.traffic.send(channel, payload.len());
        let channel_id = channel * 4 + ordering;
        // The sender fills in the sequence once the packet enters its window.
        let header = [
            PROP_CHANNELED | (peer.connection_num << 5),
            0,
            0,
            channel_id,
        ];
        let mtu = peer.path.size();
        let max_payload = mtu - CHANNELED_HEADER;
        let sender = peer
            .senders
            .entry(channel_id)
            .or_insert_with(|| Sender::new(channel_id));
        if payload.len() <= max_payload {
            sender.push([&header[..], payload].concat());
        } else {
            if !matches!(ordering, relays::RELIABLE_UNORDERED | 2) {
                return Err(format!("{} bytes cannot be sent sequenced", payload.len()));
            }
            let chunks = payload.chunks(max_payload - FRAGMENT_HEADER);
            let total = u16::try_from(chunks.len()).map_err(|_| "message too large")?;
            let id = peer.next_fragment_id;
            peer.next_fragment_id = id.wrapping_add(1);
            for (part, chunk) in chunks.enumerate() {
                let mut pkt = Vec::with_capacity(mtu);
                pkt.extend_from_slice(&header);
                pkt[0] |= 0x80;
                pkt.extend_from_slice(&id.to_le_bytes());
                pkt.extend_from_slice(&(part as u16).to_le_bytes());
                pkt.extend_from_slice(&total.to_le_bytes());
                pkt.extend_from_slice(chunk);
                sender.push(pkt);
            }
        }
        for packet in sender.send_queued(Instant::now()) {
            self.send_raw(&packet, addr);
        }
        Ok(())
    }
}

pub fn run(config: ServerConfig) -> io::Result<()> {
    let mut server = Server::bind(config)?;
    server.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn drain_outbox(server: &Server) -> Vec<(SocketAddr, Vec<u8>)> {
        std::mem::take(&mut *server.test_outbox.lock().unwrap())
    }

    #[test]
    fn admins_xml_parses_string_array() {
        let parsed = parse_admins_xml(
            "<ArrayOfString><string>did:key:one</string><string> did:key:two </string></ArrayOfString>",
        );
        assert!(parsed.contains("did:key:one"));
        assert!(parsed.contains("did:key:two"));
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn crash_report_json_escapes_control_and_quotes() {
        assert_eq!(
            json_escape("quote\" slash\\ newline\n"),
            "quote\\\" slash\\\\ newline\\n"
        );
        assert_eq!(json_escape("\u{1}"), "\\u0001");
    }

    #[test]
    fn server_info_query_response_matches_csharp_layout() {
        let config = ServerConfig {
            port: 0,
            health_port: 0,
            server_name: "Basis Server".into(),
            server_motd: "hello".into(),
            control_socket: false,
            has_file_support: false,
            ..ServerConfig::default()
        };
        let mut server = Server::bind(config).unwrap();
        let addr: SocketAddr = "127.0.0.1:4242".parse().unwrap();
        let mut query = vec![0u8; SERVER_INFO_MIN_REQUEST_BYTES];
        query[..4].copy_from_slice(&SERVER_INFO_QUERY_MAGIC.to_le_bytes());
        query[4..6].copy_from_slice(&SERVER_INFO_PROTOCOL_VERSION.to_le_bytes());
        query[6..8].copy_from_slice(&0x1234u16.to_le_bytes());
        server.handle_datagram(&query, addr).unwrap();
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, addr);
        let buf = &sent[0].1;
        let len = buf.len();
        assert_eq!(
            u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            SERVER_INFO_RESPONSE_MAGIC
        );
        assert_eq!(u16::from_le_bytes(buf[4..6].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(buf[6..8].try_into().unwrap()), 0x1234);
        assert_eq!(u16::from_le_bytes(buf[8..10].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(buf[10..12].try_into().unwrap()), 65535);
        assert!(len > 12);
        std::thread::sleep(Duration::from_millis(600));

        let mut wrapped = vec![0u8; SERVER_INFO_MIN_REQUEST_BYTES + 1];
        wrapped[0] = 8;
        wrapped[1..5].copy_from_slice(&SERVER_INFO_QUERY_MAGIC.to_le_bytes());
        wrapped[5..7].copy_from_slice(&SERVER_INFO_PROTOCOL_VERSION.to_le_bytes());
        wrapped[7..9].copy_from_slice(&0x5678u16.to_le_bytes());
        server.handle_datagram(&wrapped, addr).unwrap();
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 1);
        let buf2 = &sent[0].1;
        let len2 = buf2.len();
        assert_eq!(buf2[0] & 0x1F, 8);
        assert_eq!(
            u32::from_le_bytes(buf2[1..5].try_into().unwrap()),
            SERVER_INFO_RESPONSE_MAGIC
        );
        assert_eq!(u16::from_le_bytes(buf2[7..9].try_into().unwrap()), 0x5678);
        assert!(len2 > 13);
    }

    #[test]
    fn info_query_bucket_refills_at_csharp_rate_and_caps() {
        let now = Instant::now();
        assert_eq!(
            refill_info_tokens(0.0, now, now + Duration::from_secs(1)),
            100.0
        );
        assert_eq!(
            refill_info_tokens(150.0, now, now + Duration::from_secs(1)),
            200.0
        );
        assert_eq!(
            refill_info_tokens(10.0, now, now + Duration::from_secs(10)),
            200.0
        );
    }

    #[test]
    fn auth_timeout_scales_with_population_like_csharp() {
        assert_eq!(auth_timeout_ms(9000, 0), 9000);
        assert_eq!(auth_timeout_ms(9000, 1), 9012);
        assert_eq!(auth_timeout_ms(9000, 1000), 21_000);
        assert_eq!(auth_timeout_ms(9000, 10_000), 54_000);
        assert_eq!(auth_timeout_ms(1, 1), 13);
    }

    #[test]
    fn rate_limits_allow_a_burst_and_can_be_switched_off() {
        let mut config = ServerConfig::default();
        let count = |config: &ServerConfig, limit: Limit| {
            let Some((rate, burst)) = limit.rate(config) else {
                return usize::MAX;
            };
            let mut bucket = TokenBucket::new(burst);
            let now = bucket.refilled;
            let spent = (0..10_000).take_while(|_| bucket.try_consume(rate, burst, now));
            let spent = spent.count();
            let refilled = now + Duration::from_secs(1);
            assert!(rate < 1.0 || bucket.try_consume(rate, burst, refilled));
            spent
        };
        for (limit, burst) in [
            (Limit::Chat, 6),
            (Limit::Typing, 8),
            (Limit::Grab, 16),
            (Limit::AvatarChange, 10),
            (Limit::Ownership, 4096),
            (Limit::TalkMode, 30),
            (Limit::Shutter, 15),
            (Limit::CrashReport, 20),
        ] {
            assert_eq!(count(&config, limit), burst, "{limit:?}");
        }
        config.avatar_change_burst = 0;
        assert_eq!(count(&config, Limit::AvatarChange), 1);
        config.avatar_changes_per_second = 0.0;
        assert_eq!(count(&config, Limit::AvatarChange), usize::MAX);
    }

    #[test]
    fn connect_accept_matches_observed_header() {
        // The reference C# server's accept for connect time 0x08df31070e8b025a is
        // 06 5a028b0e0731df08 00 00 00000000.
        let connect_time = i64::from_le_bytes([0x5a, 0x02, 0x8b, 0x0e, 0x07, 0x31, 0xdf, 0x08]);
        let mut pkt = vec![0u8; 15];
        pkt[0] = PROP_CONNECT_ACCEPT;
        pkt[1..9].copy_from_slice(&connect_time.to_le_bytes());
        pkt[9] = 0;
        pkt[10] = 0;
        pkt[11..15].copy_from_slice(&0i32.to_le_bytes());
        assert_eq!(hex::encode(&pkt), "065a028b0e0731df08000000000000");
    }

    #[test]
    fn permissions_load_next_to_config_and_receive_csharp_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "basis-transport-permissions-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.xml");
        let permissions_path = dir.join("permissions.xml");
        std::fs::write(
            &permissions_path,
            r#"<?xml version="1.0" encoding="utf-8"?>
<Permissions>
  <Groups>
    <Group name="admin"><Parent name="default" /></Group>
  </Groups>
  <Users>
    <User uuid="did:key:admin"><Group name="admin" /></User>
  </Users>
</Permissions>"#,
        )
        .unwrap();

        let config = ServerConfig {
            config_path: config_path.display().to_string(),
            ..ServerConfig::default()
        };
        let (store, loaded_from) = load_permissions(&config);
        assert_eq!(loaded_from, permissions_path);

        let admin = store.effective("did:key:admin");
        assert!(admin.has(basis_permissions::NODE_ALL));
        assert!(admin.has("basis.resource.load.world"));
        assert!(admin.has("basis.resource.load.prop"));

        let regular = store.effective("did:key:regular");
        assert!(!regular.has(basis_permissions::NODE_ALL));
        assert!(regular.has("basis.resource.load.world"));
        assert!(regular.has("basis.resource.load.prop"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn quiet_server() -> Server {
        Server::bind(ServerConfig {
            port: 0,
            health_port: 0,
            control_socket: false,
            has_file_support: false,
            config_path: "does-not-exist/config.xml".into(),
            ..ServerConfig::default()
        })
        .unwrap()
    }

    pub(super) fn add_peer(server: &mut Server, id: u16, did: &str) -> SocketAddr {
        let addr = SocketAddr::from(([127, 0, 0, 1], 5000 + id));
        let mut peer = Peer::new(addr, id, 0, 0, &server.config);
        peer.authenticated = true;
        peer.verified = true;
        peer.admitted = u64::from(id);
        peer.did = did.into();
        server.peers.insert(addr, peer);
        server.content_keys.arrive(id);
        addr
    }

    fn server_with_admin_peer() -> (Server, SocketAddr) {
        let mut server = quiet_server();
        let admin = add_peer(&mut server, 1, "did:key:test");
        let store = &mut server.permissions;
        store.set_user_group("did:key:test", "admin", true);
        (server, admin)
    }

    /// An admin (`did:key:test`) and two ordinary players.
    pub(super) fn server_with_players() -> (Server, SocketAddr, SocketAddr, SocketAddr) {
        let (mut server, admin) = server_with_admin_peer();
        let alice = add_peer(&mut server, 2, "did:key:alice");
        let bob = add_peer(&mut server, 3, "did:key:bob");
        (server, admin, alice, bob)
    }

    #[test]
    fn unauthenticated_peers_reach_no_handler_on_any_path() {
        let (mut server, admin) = server_with_admin_peer();
        let load = client_load(1, "w", [false; 4], 0);
        server.handle_load_resource(admin, &load).unwrap();
        // Claims the admin's DID without having signed the login.
        let addr = add_peer(&mut server, 9, "did:key:test");
        server.peers.get_mut(&addr).unwrap().authenticated = false;
        drain_outbox(&server);

        const TOGGLE: u8 = 19;
        let unreliable = [PROP_UNRELIABLE, ADMIN_CHANNEL, TOGGLE];
        let channeled = [PROP_CHANNELED, 0, 0, ADMIN_CHANNEL * 4 + 2, TOGGLE];
        let merged = [&[PROP_MERGED, 3, 0][..], &unreliable].concat();
        let compact = [PROP_COMPACT_MERGED, ADMIN_CHANNEL, 1, TOGGLE];
        let compact_raw = [&[PROP_COMPACT_MERGED, 0x40, 3][..], &unreliable].concat();
        let packets: [&[u8]; 5] = [&unreliable, &channeled, &merged, &compact, &compact_raw];
        for (index, packet) in packets.iter().enumerate() {
            server.handle_datagram(packet, addr).unwrap();
            assert!(
                !server.config.props_locked,
                "packet {index} reached the handler"
            );
            assert_eq!(server.peers[&addr].preauth_drops, index as u32 + 1);
        }
        let unload = [
            &[PROP_UNRELIABLE, UNLOAD_RESOURCE_CHANNEL][..],
            &build_unload_resource(1, "w"),
        ]
        .concat();
        server.handle_datagram(&unload, addr).unwrap();
        assert!(server.resources.contains_key("w"));

        // The same packet works once the login is verified.
        server.peers.get_mut(&addr).unwrap().authenticated = true;
        server.handle_datagram(&unreliable, addr).unwrap();
        assert!(server.config.props_locked);
    }

    /// Unreliable datagrams sent to `to` on `channel`, without the two header bytes.
    fn unreliable_to(sent: &[(SocketAddr, Vec<u8>)], to: SocketAddr, channel: u8) -> Vec<Vec<u8>> {
        sent.iter()
            .filter(|(addr, p)| *addr == to && p[0] & 0x1F == PROP_UNRELIABLE && p[1] == channel)
            .map(|(_, packet)| packet[2..].to_vec())
            .collect()
    }

    fn speak(server: &mut Server, from: SocketAddr) -> Vec<(SocketAddr, Vec<u8>)> {
        drain_outbox(server);
        server
            .handle_datagram(&[PROP_UNRELIABLE, VOICE_CHANNEL, 5, 2, 0xAA, 0xBB], from)
            .unwrap();
        drain_outbox(server)
    }

    #[test]
    fn voice_reaches_only_the_players_the_speaker_listed() {
        let (mut server, admin, alice, bob) = server_with_players();
        assert!(speak(&mut server, alice).is_empty(), "nobody is listed yet");

        let mut list = |channel: u8, body: &[u8]| {
            let packet = [&[PROP_UNRELIABLE, channel], body].concat();
            server.handle_datagram(&packet, alice).unwrap();
            let sent = speak(&mut server, alice);
            [admin, bob].map(|to| unreliable_to(&sent, to, VOICE_CHANNEL).len())
        };
        // Alice is 2, Bob 3 and the admin 1; 99 is nobody.
        assert_eq!(list(AUDIO_RECIPIENTS_CHANNEL, &[2, 3, 0, 99, 0]), [0, 1]);
        assert_eq!(
            list(AUDIO_RECIPIENTS_CHANNEL, &[2, 1, 0]),
            [0, 1],
            "cut short: ignored"
        );
        assert_eq!(list(AUDIO_RECIPIENTS_LARGE_CHANNEL, &[1, 0, 1, 0]), [1, 0]);
        assert_eq!(list(AUDIO_RECIPIENTS_INVERTED_CHANNEL, &[1, 3, 0]), [1, 0]);
        assert_eq!(
            list(AUDIO_RECIPIENTS_INVERTED_LARGE_CHANNEL, &[0, 0]),
            [1, 1]
        );
        assert_eq!(
            list(AUDIO_RECIPIENTS_BITFIELD_CHANNEL, &[1, 0, 0b1100]),
            [0, 1]
        );
        assert_eq!(
            list(AUDIO_RECIPIENTS_BITFIELD_CHANNEL, &[0, 0]),
            [0, 1],
            "empty: ignored"
        );
        assert_eq!(list(AUDIO_RECIPIENTS_CHANNEL, &[0]), [0, 0]);
    }

    #[test]
    fn muted_and_locked_speakers_are_not_heard() {
        let (mut server, _, alice, bob) = server_with_players();
        server.peers.get_mut(&alice).unwrap().voice_recipients = vec![3];
        let heard = |server: &mut Server| {
            !unreliable_to(&speak(server, alice), bob, VOICE_CHANNEL).is_empty()
        };
        assert!(heard(&mut server));
        server.mutes.apply("did:key:alice", true, true);
        assert!(!heard(&mut server));
        server.mutes.apply("did:key:alice", true, false);
        server.config.voice_chat_locked = true;
        assert!(!heard(&mut server));
    }

    #[test]
    fn ids_above_255_use_the_large_channels() {
        let (mut server, _, _, bob) = server_with_players();
        let far = add_peer(&mut server, 260, "did:key:far");
        server.peers.get_mut(&far).unwrap().voice_recipients = vec![3];
        let sent = speak(&mut server, far);
        assert!(unreliable_to(&sent, bob, VOICE_CHANNEL).is_empty());
        assert_eq!(
            unreliable_to(&sent, bob, VOICE_LARGE_CHANNEL),
            [[4, 1, 5, 2, 0xAA, 0xBB]]
        );

        server.config.bundle_compression = false;
        let still = Pose {
            payload: vec![0; 159],
            additional: Vec::new(),
        };
        server.movements.insert(260, avatars::Movement::new(still));
        let start = Instant::now();
        server.update_avatars(start);
        let frames = unreliable_to(&drain_outbox(&server), bob, LARGE_AVATAR_VERY_LOW_CHANNEL);
        assert_eq!(frames[0][..4], [4, 1, 0, 0]);
        let request = [DELTA_KEYFRAME_REQUEST, 4, 1];
        server.handle_delta(bob, &request).unwrap();
        server.update_avatars(start + Duration::from_millis(500));
        let frames = unreliable_to(&drain_outbox(&server), bob, LARGE_AVATAR_HIGH_CHANNEL);
        assert_eq!(frames[0][..4], [4, 1, 0, 0]);
        let mut moved = vec![0; 160];
        moved[..2].copy_from_slice(&[1, 9]);
        server.handle_pose(far, &moved, false);
        server.update_avatars(start + Duration::from_secs(1));
        let deltas = unreliable_to(&drain_outbox(&server), bob, DELTA_AVATAR_CHANNEL);
        assert_eq!(deltas[0][..6], [3 | 8, 4, 1, 0, 1, 0]);
    }

    #[test]
    fn unproven_logins_cannot_keep_the_owner_out() {
        let (mut server, _) = server_with_admin_peer();
        let session = |server: &mut Server, id: u16| {
            let addr = add_peer(server, id, "did:key:owner");
            server.peers.get_mut(&addr).unwrap().authenticated = false;
            addr
        };
        let squatters = [session(&mut server, 10), session(&mut server, 11)];
        let first = session(&mut server, 12);
        let second = session(&mut server, 13);
        let third = session(&mut server, 14);
        for addr in [first, second] {
            server.peers.get_mut(&addr).unwrap().metadata.display_name = "owner".into();
            server.admit(addr);
            assert!(server.peers[&addr].authenticated);
        }
        // The limit is two proven sessions: the oldest one makes room.
        server.peers.get_mut(&third).unwrap().metadata.display_name = "owner".into();
        server.admit(third);
        assert!(!server.peers.contains_key(&first));
        assert!(server.peers[&second].authenticated && server.peers[&third].authenticated);
        assert!(squatters
            .iter()
            .all(|addr| !server.peers[addr].authenticated));
    }

    #[test]
    fn a_reused_id_inherits_nothing() {
        let (mut server, _, alice, bob) = server_with_players();
        server.peers.get_mut(&alice).unwrap().voice_recipients = vec![3];
        server.opus_user_bitrates.insert(3, 6_000);
        server.announce_mode.insert(3);
        server.full_quality.insert(3);
        server.remove_peer(bob);
        add_peer(&mut server, 3, "did:key:newcomer");
        assert!(server.peers[&alice].voice_recipients.is_empty());
        assert!(!server.opus_user_bitrates.contains_key(&3));
        assert!(!server.announce_mode.contains(&3) && !server.full_quality.contains(&3));
    }

    #[test]
    fn logins_in_progress_are_capped_per_network_except_on_loopback() {
        let (mut server, _) = server_with_admin_peer();
        server.config.max_pending_logins_per_address = 2;
        server.config.max_pending_logins = 3;
        let pend = |server: &mut Server, id: u16, endpoint: &str| {
            let addr: SocketAddr = endpoint.parse().unwrap();
            let peer = Peer::new(addr, id, 0, 0, &server.config);
            server.peers.insert(addr, peer);
        };
        let may = |server: &Server, ip: &str| server.may_start_login(ip.parse().unwrap());
        pend(&mut server, 20, "[2001:db8::1]:1");
        pend(&mut server, 21, "[2001:db8::ffff]:1");
        assert!(!may(&server, "2001:db8::2"), "same /64");
        assert!(may(&server, "2001:db8:0:1::2"));
        pend(&mut server, 22, "192.0.2.1:1");
        assert!(!may(&server, "198.51.100.1"), "total reached");
        assert!(may(&server, "127.0.0.1") && may(&server, "::ffff:127.0.0.1"));
        server.config.max_pending_logins = 0;
        assert!(may(&server, "198.51.100.1"));
    }

    #[test]
    fn a_closed_server_lets_in_who_belongs_there() {
        use basis_config::RestrictionMode::*;
        let (mut server, _) = server_with_admin_peer();
        let enters = |server: &mut Server, mode, did: &str, name: &str| {
            server.config.restriction_mode = mode;
            let addr = add_peer(server, 40, did);
            let peer = server.peers.get_mut(&addr).unwrap();
            peer.authenticated = false;
            peer.metadata.display_name = name.into();
            server.admit(addr);
            let entered = server.peers.contains_key(&addr);
            server.remove_peer(addr);
            entered
        };
        server.allowlist.add("did:key:friend");
        server.ban_list.insert("did:key:foe".into());
        server.rejoin = Some(["did:key:here".to_string()].into());
        for (mode, did, name, expected) in [
            (Normal, "did:key:foe", "x", true),
            (Normal, "did:key:any", " \u{200B}", false),
            (AllowList, "did:key:friend", "x", true),
            (AllowList, "did:key:any", "x", false),
            (AllowList, "did:key:test", "x", true),
            (BanList, "did:key:foe", "x", false),
            (BanList, "did:key:any", "x", true),
            (RejoinOnly, "did:key:here", "x", true),
            (RejoinOnly, "did:key:any", "x", false),
            (RejoinOnly, "did:key:test", "x", true),
        ] {
            let entered = enters(&mut server, mode, did, name);
            assert_eq!(entered, expected, "{mode:?} {did}");
        }
    }

    #[test]
    fn unreadable_messages_are_counted_until_the_client_is_dropped() {
        let (mut server, _, alice, _) = server_with_players();
        for count in 1..ERRORS_BEFORE_DISCONNECT {
            drain_outbox(&server);
            server.dispatch_app(alice, METADATA_CHANNEL, &[], RELIABLE_ORDERED);
            let warned = !sent_on(&server, alice, ADMIN_CHANNEL).is_empty();
            assert_eq!(warned, count == ERRORS_BEFORE_WARNING);
        }
        server.dispatch_app(alice, CHAT_CHANNEL, &[], RELIABLE_ORDERED);
        assert!(!server.peers.contains_key(&alice));
    }

    /// A client LoadResource; `flags` are persist, static, static-admin and modify-scale.
    pub(super) fn client_load(mode: u8, id: &str, flags: [bool; 4], strategy: u8) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(mode);
        for text in [id, "", "u", "did:key:somebody-else"] {
            w.put_string(text);
        }
        w.put_bool(true); // admin-locked
        for flag in flags {
            w.put_bool(flag);
        }
        w.put_u8(strategy);
        if mode == 0 {
            for _ in 0..10 {
                w.put_f32(1.0);
            }
        }
        w.into_vec()
    }

    /// Sends the LiteNetLib disconnect packet of `from`.
    pub(super) fn leave(server: &mut Server, from: SocketAddr) {
        let time = server.peers[&from].connect_time.to_le_bytes();
        let farewell = [&[PROP_DISCONNECT][..], &time].concat();
        server.handle_datagram(&farewell, from).unwrap();
        assert!(!server.peers.contains_key(&from));
    }

    pub(super) fn sent_on(server: &Server, to: SocketAddr, channel: u8) -> Vec<Vec<u8>> {
        drain_outbox(server)
            .into_iter()
            .filter(|(addr, p)| *addr == to && p[0] & 0x1F == PROP_CHANNELED && p[3] / 4 == channel)
            .map(|(_, p)| p[CHANNELED_HEADER..].to_vec())
            .collect()
    }

    /// A chat datagram as the client's reliable channel sends it.
    fn chat_packet(sequence: u16, text: &str) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(PROP_CHANNELED);
        w.put_u16(sequence);
        w.put_u8(CHAT_CHANNEL * 4 + 2);
        w.put_u16(text.len() as u16);
        w.put_bytes(text.as_bytes());
        w.put_bool(false);
        w.into_vec()
    }

    #[test]
    fn a_lost_packet_is_not_acknowledged_and_order_is_kept() {
        let (mut server, _, alice, bob) = server_with_players();
        let ack = |server: &Server| {
            let sent = drain_outbox(server);
            let ack = sent.iter().find(|(to, p)| *to == alice && p[0] == PROP_ACK);
            let chats = sent
                .iter()
                .filter(|(to, p)| *to == bob && p[0] == PROP_CHANNELED)
                .count();
            (ack.unwrap().1[4], chats)
        };
        server.handle_datagram(&chat_packet(0, "a"), alice).unwrap();
        assert_eq!(ack(&server), (0b001, 1));
        server.handle_datagram(&chat_packet(2, "c"), alice).unwrap();
        assert_eq!(ack(&server), (0b101, 0));
        server.handle_datagram(&chat_packet(1, "b"), alice).unwrap();
        assert_eq!(ack(&server), (0b111, 2));
    }

    #[test]
    fn messages_after_a_fragmented_one_are_handled() {
        let (mut server, _, alice, bob) = server_with_players();
        let whole = chat_packet(0, "split");
        let (head, body) = whole.split_at(CHANNELED_HEADER);
        for (part, chunk) in body.chunks(5).enumerate() {
            let mut packet = head.to_vec();
            packet[0] |= 0x80;
            packet[1] = part as u8;
            for field in [7, part as u16, body.len().div_ceil(5) as u16] {
                packet.extend_from_slice(&field.to_le_bytes());
            }
            packet.extend_from_slice(chunk);
            server.handle_datagram(&packet, alice).unwrap();
        }
        server
            .handle_datagram(&chat_packet(2, "next"), alice)
            .unwrap();
        assert_eq!(sent_on(&server, bob, CHAT_CHANNEL).len(), 2);
    }

    #[test]
    fn unacknowledged_packets_are_repeated_until_a_merged_ack_arrives() {
        let (mut server, admin) = server_with_admin_peer();
        server.send_reliable(admin, CHAT_CHANNEL, b"x");
        let first = drain_outbox(&server);
        // Far more often than the five attempts it used to get.
        let mut now = Instant::now();
        for _ in 0..20 {
            now += Duration::from_millis(30);
            server.update_peers(now);
            assert_eq!(drain_outbox(&server), first);
        }
        let mut merged = vec![PROP_MERGED, 21, 0, PROP_ACK, 0, 0, CHAT_CHANNEL * 4 + 2, 1];
        merged.resize(3 + 21, 0);
        server.handle_datagram(&merged, admin).unwrap();
        server.update_peers(now + Duration::from_millis(30));
        assert!(drain_outbox(&server).is_empty());
    }

    #[test]
    fn large_messages_are_split_and_sequenced_ones_refused() {
        let (mut server, admin) = server_with_admin_peer();
        let payload: Vec<u8> = (0..300_000u32).map(|value| value as u8).collect();
        server.send_reliable(admin, CHAT_CHANNEL, &payload);
        assert!(server
            .send_ordered(admin, EVENTS_CHANNEL, &payload, relays::SEQUENCED)
            .is_err());
        let mut client = Receiver::new(CHAT_CHANNEL * 4 + 2);
        let (mut fragments, mut got) = (Fragments::default(), Vec::new());
        loop {
            let sent = drain_outbox(&server);
            if sent.is_empty() {
                break;
            }
            assert!(sent.len() <= crate::reliable::WINDOW);
            for (_, packet) in sent {
                assert!(packet.len() <= path_mtu::SMALLEST);
                let sequence = u16::from_le_bytes([packet[1], packet[2]]);
                let received = client.receive(sequence, &packet);
                for part in received.deliver {
                    got.extend(fragments.accept(&part, Instant::now()));
                }
                let (start, bits) = received.ack.unwrap();
                let mut ack = vec![PROP_ACK];
                ack.extend_from_slice(&start.to_le_bytes());
                ack.push(packet[3]);
                ack.extend_from_slice(&bits);
                server.handle_datagram(&ack, admin).unwrap();
            }
        }
        assert_eq!(got, [payload]);
    }

    /// What a client sends from its new address once told that nobody knows it there.
    pub(super) fn moved(connect_time: i64, conn: u8, id: i32) -> Vec<u8> {
        let head = [PROP_PEER_NOT_FOUND];
        let time = connect_time.to_le_bytes();
        [&head[..], &time, &[conn, 1], &id.to_le_bytes()].concat()
    }

    #[test]
    fn a_player_keeps_the_session_at_a_new_address() {
        let (mut server, _, alice, _) = server_with_players();
        let elsewhere: SocketAddr = "192.0.2.7:9".parse().unwrap();
        let peer = server.peers.get_mut(&alice).unwrap();
        peer.connect_time = 77;
        peer.inbound_cipher = Some(basis_crypto::PacketCipher::new(&[7; 32]));
        let say = |server: &mut Server, packet: &[u8]| -> Vec<Vec<u8>> {
            server.handle_datagram(packet, elsewhere).unwrap();
            let sent = drain_outbox(server);
            sent.into_iter().map(|(_, packet)| packet).collect()
        };
        let nothing: Vec<Vec<u8>> = Vec::new();
        assert_eq!(
            say(&mut server, &[PROP_PING, 1, 0]),
            [[PROP_PEER_NOT_FOUND]]
        );
        for wrong in [moved(78, 0, 2), moved(77, 1, 2), moved(77, 0, 3)] {
            assert_eq!(say(&mut server, &wrong), [[PROP_PEER_NOT_FOUND, 1]]);
        }
        assert_eq!(say(&mut server, &moved(77, 0, 2)), nothing);
        assert_eq!(server.player(2), Some(alice), "has not used the key yet");
        server.peers.get_mut(&alice).unwrap().inbound_proven = true;
        server.config.allow_address_change = false;
        let refused: Vec<Vec<u8>> = say(&mut server, &moved(77, 0, 2));
        assert_eq!(refused, [[PROP_PEER_NOT_FOUND, 1]]);
        server.config.allow_address_change = true;
        assert_eq!(say(&mut server, &moved(77, 0, 2)), nothing);
        assert_eq!(server.player(2), Some(elsewhere));
        assert!(!server.peers.contains_key(&alice));
    }

    #[test]
    fn a_client_that_forgot_the_connection_is_dropped() {
        let (mut server, _, alice, _) = server_with_players();
        server.peers.get_mut(&alice).unwrap().remote_id = 5;
        let packet = [PROP_PEER_NOT_FOUND];
        server.handle_datagram(&packet, alice).unwrap();
        assert_eq!(drain_outbox(&server), [(alice, moved(0, 0, 5))]);
        let packet = [PROP_PEER_NOT_FOUND, 1];
        server.handle_datagram(&packet, alice).unwrap();
        assert!(!server.peers.contains_key(&alice));
    }

    #[test]
    fn only_whole_size_probes_are_answered() {
        let (mut server, _, alice, _) = server_with_players();
        let probe = |size: usize, stated: u32| {
            let mut packet = vec![0; size];
            packet[0] = PROP_MTU_CHECK;
            packet[1..5].copy_from_slice(&stated.to_le_bytes());
            packet[size - 4..].copy_from_slice(&stated.to_le_bytes());
            packet
        };
        for (size, stated, answered) in [
            (1023, 1023, false),
            (1164, 1164, true),
            (1164, 1165, false),
            (1432, 1432, true),
            (1433, 1433, false),
        ] {
            server.handle_datagram(&probe(size, stated), alice).unwrap();
            let sent = drain_outbox(&server);
            assert_eq!(sent.len(), usize::from(answered), "{size} {stated}");
            assert!(sent
                .iter()
                .all(|(_, p)| p[0] == PROP_MTU_OK && p.len() == size));
        }
    }

    #[test]
    fn control_packets_stay_readable_until_the_client_has_sealed_one() {
        let (mut server, _) = server_with_admin_peer();
        let addr = add_peer(&mut server, 9, "did:key:new");
        let key = [7; 32];
        let peer = server.peers.get_mut(&addr).unwrap();
        peer.authenticated = false;
        peer.inbound_cipher = Some(basis_crypto::PacketCipher::new(&key));
        let mut client = basis_crypto::PacketCipher::new(&key);
        let mut opens = |packet: &[u8]| server.open_inbound(addr, &mut packet.to_vec());

        // The accept was lost, so the client asks again; it has no key yet.
        let connect_request = [PROP_CONNECT_REQUEST; 40];
        assert!(opens(&connect_request));
        assert!(opens(&[PROP_ACK, 0, 0, 2]));
        for user_data in [
            PROP_UNRELIABLE,
            PROP_CHANNELED,
            PROP_MERGED,
            PROP_COMPACT_MERGED,
        ] {
            assert!(!opens(&[user_data; 40]), "property {user_data}");
        }
        let mut sealed = vec![PROP_PING, 1, 0];
        client.seal(&mut sealed);
        assert!(opens(&sealed));
        assert!(!opens(&sealed), "replayed");
        assert!(!opens(&connect_request));
        assert!(
            !opens(&[PROP_DISCONNECT; 9]),
            "only the key holder may disconnect"
        );
        assert!(opens(&[PROP_SHUTDOWN_OK]));
    }
}
