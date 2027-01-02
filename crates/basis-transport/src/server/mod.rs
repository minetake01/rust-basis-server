use crate::bucket::Bucket;
use crate::files::allowlist::AllowList;
use crate::files::bans::BanStore;
use crate::files::mutes::MuteStore;
use crate::files::Files;
use crate::net::reliable::delivery::*;
use crate::net::transport::{Arrival, Connection, Transport};
use basis_avatar::repack;
use basis_clock::Instant;
use basis_config::ServerConfig;
use basis_health::HealthConfig;
use basis_logging::{debug, error, info, warn};
use basis_permissions::nodes;
use basis_protocol::*;
use basis_status::Status;
use basis_wire::{Reader, Writer};
use ed25519_dalek::{Signature, Verifier};
use keys::ledger as content_keys;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use storage::store::Storage;

mod admin;
mod avatars;
mod cameras;
mod clips;
mod events;
mod hosting;
mod images;
mod info;
mod keys;
mod library;
mod login;
mod logs;
mod media;
mod objects;
mod peers;
mod plugins;
mod preloads;
mod relays;
mod saved;
mod screens;
mod shares;
mod storage;
mod voice;

use info::InfoQueries;
use login::HEADLESS_DISALLOWED;
use peers::{Content, Limit, Peer};

const RX_BUFFER_BYTES: usize = 65535;
/// C# `NetworkIntervalPoll`: how often resends, pings and timeouts are looked at.
const UPDATE_INTERVAL: Duration = Duration::from_millis(15);
/// With less time to spare than this, the server is in a hurry.
const ENOUGH_IDLE: f64 = 0.3;
/// For how long to handle datagrams at least, if there are that many.
const LEAST_BURST: Duration = Duration::from_millis(5);

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Messages a client may send that make no sense before it is told, and before it is dropped.
const ERRORS_BEFORE_WARNING: u32 = 50;
const ERRORS_BEFORE_DISCONNECT: u32 = 500;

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

fn limit_repeated_lines(config: &ServerConfig) {
    let seconds = config.repeated_log_interval_seconds.max(0) as u64;
    basis_logging::set_repeat_interval(Duration::from_secs(seconds));
}

/// Who may come in.
struct Access {
    allowlist: AllowList,
    ban_list: HashSet<String>,
    /// Who may come back while the server is closed to everybody else.
    rejoin: Option<HashSet<String>>,
    bans: BanStore,
}

/// How clients are to encode voice.
struct Opus {
    packet_loss: u8,
    frame_duration: u8,
    /// Zero means that they decide.
    bitrate: i32,
    /// Of players for whom an admin has chosen another one.
    own_bitrates: HashMap<u16, i32>,
}

pub struct Server {
    /// Also holds the current state of every lock and limit an admin can change.
    config: ServerConfig,
    net: Transport,
    peers: BTreeMap<u16, Peer>,
    admissions: u64,
    /// Players the others have not been told of yet: admission, id and introduction.
    arrivals: Vec<(u64, u16, Vec<u8>)>,
    // Rights and moderation.
    permissions: basis_permissions::PermissionStore,
    access: Access,
    mutes: MuteStore,
    blocked_words: Vec<String>,
    crash_seen: HashMap<String, HashSet<u64>>,
    // Settings that last until the server stops.
    headless_audio_off: bool,
    opus: Opus,
    announce_mode: HashSet<u16>,
    shout_mode: HashSet<u16>,
    /// Players everybody sees in full quality.
    full_quality: HashSet<u16>,
    // What is in the instance.
    avatars: avatars::Avatars,
    cameras: HashMap<u16, cameras::Camera>,
    spheres: HashMap<String, shares::Sphere>,
    resources: HashMap<String, Resource>,
    sync_loads: HashMap<String, preloads::SyncLoad>,
    predownloads: preloads::Predownloads,
    saved: saved::Saved,
    /// World switches waiting for their delay.
    delayed_worlds: Vec<(Instant, Resource)>,
    ownership: HashMap<String, u16>,
    net_ids: HashMap<String, u16>,
    net_id_counts: HashMap<String, usize>,
    library: library::Library,
    screens: HashMap<u16, screens::session::Session>,
    images: images::cache::Images,
    clips: clips::cache::Clips,
    hosting: hosting::Hosting,
    storage: Option<Storage>,
    p2p: basis_p2p::Broker,
    keys: keys::Keys,
    /// Shared with the health endpoint, the REST API and basisctl.
    status: Arc<Status>,
    telemetry: basis_telemetry::Telemetry,
    control: Option<basis_control::ControlServer>,
    info_queries: InfoQueries,
    next_update: Instant,
}

impl Server {
    pub fn bind(mut config: ServerConfig) -> io::Result<Self> {
        admin::sanitize(&mut config);
        limit_repeated_lines(&config);
        let status = Arc::new(Status::new(&config.server_name, config.peer_limit));
        let net = Transport::bind(&config, Arc::clone(&status))?;
        basis_health::start(
            HealthConfig {
                host: config.health_host.clone(),
                port: config.health_port,
                path: config.health_path.clone(),
                enable_statistics: config.enable_statistics,
                version: PROTOCOL_VERSION.to_string(),
            },
            Arc::clone(&status),
        );
        if config.api_enabled && !config.api_key.is_empty() {
            basis_health::api::start(
                &config.api_host,
                config.api_port,
                &config.api_key,
                Arc::clone(&status),
            )?;
        }
        let files = Files(&config);
        let mut telemetry = basis_telemetry::Telemetry::new();
        let peer_bytes = size_of::<Peer>() + size_of::<Connection>();
        telemetry.log_startup(&config, peer_bytes, RX_BUFFER_BYTES);
        let admins = files.admins();
        let admin_list: Vec<&str> = admins.iter().map(String::as_str).collect();
        info!("Loaded Admins {} {}", admins.len(), admin_list.join(", "));
        if config.use_auth_identity {
            info!("DidAuthIdentity initialized.");
        }
        info!("Listening on UDP port {}", config.port);
        info!("  IPv4 bind: {}", config.bind);
        info!("[P2P] Broker initialised.");
        info!("Server Worker Threads Booted");
        let library = library::Library::load();
        info!(
            "Default library loaded with {} item(s).",
            library.items.len()
        );
        let control = if config.control_socket {
            basis_control::default_path().and_then(|path| {
                basis_control::ControlServer::start(basis_control::ControlConfig {
                    path,
                    status: Arc::clone(&status),
                    port: config.port,
                    protocol: PROTOCOL_VERSION,
                    started: Instant::now(),
                })
            })
        } else {
            None
        };
        let permissions = files.permissions();
        let now = Instant::now();
        let mut server = Self {
            peers: BTreeMap::new(),
            net,
            admissions: 0,
            arrivals: Vec::new(),
            permissions,
            access: Access {
                allowlist: files.allowlist(),
                ban_list: files.ban_list(),
                rejoin: None,
                bans: files.bans(),
            },
            mutes: files.mutes(),
            blocked_words: files.blocked_words(),
            crash_seen: HashMap::new(),
            headless_audio_off: false,
            opus: Opus {
                packet_loss: 10,
                frame_duration: Self::initial_frame_duration(&config),
                bitrate: 0,
                own_bitrates: HashMap::new(),
            },
            announce_mode: HashSet::new(),
            shout_mode: HashSet::new(),
            full_quality: HashSet::new(),
            avatars: Default::default(),
            cameras: HashMap::new(),
            spheres: HashMap::new(),
            resources: HashMap::new(),
            sync_loads: HashMap::new(),
            predownloads: Default::default(),
            saved: Default::default(),
            delayed_worlds: Vec::new(),
            ownership: HashMap::new(),
            net_ids: HashMap::new(),
            net_id_counts: HashMap::new(),
            library,
            screens: HashMap::new(),
            images: Default::default(),
            clips: Default::default(),
            hosting: Default::default(),
            storage: storage::open(&config),
            p2p: basis_p2p::Broker::default(),
            keys: Default::default(),
            status,
            telemetry,
            control,
            info_queries: InfoQueries::default(),
            next_update: now,
            config,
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

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.net.local_addr()
    }

    pub fn run(&mut self) -> io::Result<()> {
        let mut inbound = self.net.listen()?;
        // The share of its time the server has spent waiting lately.
        let mut idle = 1.0;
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
                self.announce_arrivals();
                self.update_connections(iteration, inbound.is_behind());
                self.update_cameras(iteration);
                self.expire_spheres(iteration);
                self.reap_stale_peers(iteration);
                self.net.repeat_disconnects(iteration);
                self.update_downloads(iteration);
                self.update_keys(iteration);
                self.update_images(iteration);
                self.update_clips(iteration);
                self.flush_hosting();
                self.update_storage(iteration);
                self.reap_auth_timeouts();
            }
            self.update_avatars(iteration);
            self.carry_out_requests();
            let before_receive = Instant::now();
            let mut until = self.next_update;
            if !self.avatars.movements.is_empty() {
                until = until.min(self.avatars.next_poses);
            }
            if let Some(flush) = self.net.flush(before_receive) {
                until = until.min(flush);
            }
            let mut received = inbound.next(until.duration_since(before_receive))?;
            let after_receive = Instant::now();
            // If everything is late, this still gets its time: clients repeat what is not
            // acknowledged, so a backlog here would make for even more to do.
            let until = until.max(after_receive + LEAST_BURST);
            while let Some((mut datagram, addr)) = received {
                self.status
                    .counters
                    .rx_packets
                    .fetch_add(1, Ordering::Relaxed);
                self.status
                    .counters
                    .rx_bytes
                    .fetch_add(datagram.len() as u64, Ordering::Relaxed);
                self.net.heard = inbound.since;
                if self.net.unseal(&mut datagram, addr) {
                    if let Err(e) = self.handle_datagram(&datagram, addr) {
                        debug!("packet from {addr} rejected: {e}");
                    }
                }
                if Instant::now() >= until {
                    break;
                }
                received = inbound.next(Duration::ZERO)?;
            }
            self.net.heard = None;
            let finished = Instant::now();
            let waited = (after_receive - before_receive).as_secs_f64();
            let passed = (finished - iteration).as_secs_f64();
            // What happened half a second ago hardly counts any more.
            idle += (waited - idle * passed) * 8.0 / (1.0 + 8.0 * passed);
            self.net.hurry = idle < ENOUGH_IDLE;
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
        for id in self.peers.keys().copied().collect::<Vec<_>>() {
            self.net.disconnect(id, &[], &self.config);
        }
    }

    fn update_connections(&mut self, now: Instant, behind: bool) {
        let resends = self.net.update(now, behind, &self.config);
        if resends > 0 {
            self.telemetry.record_reliable(resends, 0);
        }
    }

    fn report_telemetry(&mut self) {
        let online = self.players().len();
        let reliable_queue = self.net.unacknowledged();
        let sent = std::mem::take(&mut self.avatars.totals);
        self.telemetry.record_bundles(
            sent.bundles,
            sent.bundled_messages,
            sent.raw_bytes,
            sent.wire_bytes,
            sent.single_messages,
        );
        let failures = self
            .status
            .counters
            .send_failures
            .swap(0, Ordering::Relaxed);
        self.telemetry.record_send_failures(failures);
        self.telemetry.report(basis_telemetry::Counters {
            online,
            peer_limit: self.config.peer_limit,
            pending_auth: self.peers.len() - online,
            reliable_queue,
            rx_packets: self.status.counters.rx_packets.load(Ordering::Relaxed),
            tx_packets: self.status.counters.tx_packets.load(Ordering::Relaxed),
            rx_bytes: self.status.counters.rx_bytes.load(Ordering::Relaxed),
            tx_bytes: self.status.counters.tx_bytes.load(Ordering::Relaxed),
        });
    }

    fn handle_datagram(&mut self, data: &[u8], from: SocketAddr) -> Result<(), String> {
        if self.answer_info_query(data, from) {
            return Ok(());
        }
        match self.net.receive(data, from, &self.config)? {
            Arrival::Nothing => {}
            Arrival::Request(request) => self.handle_request(&request)?,
            Arrival::Introduction(message) => {
                let prediction = self.config.nat_port_prediction.clamp(0, 255) as u8;
                if self.config.nat_punch_enabled {
                    for (to, message) in self.p2p.introduce(from, message, prediction) {
                        self.net.send_introduction(to, &message);
                    }
                }
            }
            Arrival::Parts(id, parts) => {
                for part in &parts {
                    // Whoever fails to log in is gone after that; the rest is then ignored.
                    for message in self.net.accept_part(id, part) {
                        self.dispatch(id, message.channel, &message.payload, message.delivery);
                    }
                }
            }
            Arrival::Left(id) => self.remove_peer(id),
        }
        Ok(())
    }

    /// C# `BasisNetworkMessageProcessor`.
    fn dispatch(&mut self, from: u16, channel: u8, payload: &[u8], delivery: u8) {
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        self.net.traffic.receive(channel, payload.len());
        // Until the login is verified the peer's DID is only a claim, so nothing but the login
        // itself may reach a handler.
        if !peer.authenticated && channel != AUTH_IDENTITY_CHANNEL {
            peer.preauth_drops = peer.preauth_drops.saturating_add(1);
            let count = peer.preauth_drops;
            if count <= 5 || count % 100 == 0 {
                error!(
                    "Pre-auth message on channel {channel} from peer {from} before authentication (error #{count})."
                );
            }
            return;
        }
        let Err(problem) = self.handle_message(from, channel, payload, delivery) else {
            return;
        };
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        peer.errors += 1;
        let count = peer.errors;
        if count <= 5 || count % 100 == 0 {
            error!("Bad message on channel {channel} from peer {from} (error #{count}): {problem}");
        }
        if count == ERRORS_BEFORE_WARNING {
            let warning = "The server has detected an issue with your client or connection. You may experience problems.";
            self.send_back(from, warning);
        } else if count >= ERRORS_BEFORE_DISCONNECT {
            error!("Peer {from} exceeded {count} protocol errors; disconnecting.");
            self.net.disconnect(from, &[], &self.config);
            self.remove_peer(from);
        }
    }

    /// The error says why a message could not be read, or that nobody handles it.
    fn handle_message(
        &mut self,
        from: u16,
        channel: u8,
        payload: &[u8],
        delivery: u8,
    ) -> Result<(), String> {
        match channel {
            AUTH_IDENTITY_CHANNEL => self.handle_auth_response(from, payload),
            VOICE_CHANNEL => return self.handle_voice(from, payload),
            ANNOUNCE_VOICE_CHANNEL => return self.handle_announcement(from, payload),
            AUDIO_RECIPIENTS_CHANNEL => self.handle_voice_recipients(from, payload, false, false),
            AUDIO_RECIPIENTS_LARGE_CHANNEL => {
                self.handle_voice_recipients(from, payload, true, false)
            }
            AUDIO_RECIPIENTS_INVERTED_CHANNEL => {
                self.handle_voice_recipients(from, payload, false, true)
            }
            AUDIO_RECIPIENTS_INVERTED_LARGE_CHANNEL => {
                self.handle_voice_recipients(from, payload, true, true)
            }
            AUDIO_RECIPIENTS_BITFIELD_CHANNEL => self.handle_voice_bitfield(from, payload),
            PLAYER_AVATAR_HIGH_CHANNEL => self.handle_pose(from, payload, false),
            PLAYER_AVATAR_HIGH_ADDITIONAL_CHANNEL => self.handle_pose(from, payload, true),
            DELTA_AVATAR_CHANNEL => return self.handle_delta(from, payload),
            AVATAR_CHANGE_CHANNEL => return self.handle_avatar_change(from, payload),
            AVATAR_CHANNEL | DIRECT_AVATAR_CHANNEL => {
                let data = parse_avatar_data(payload)?;
                self.relay_avatar_data(from, channel, &data, delivery);
            }
            SCENE_CHANNEL | DIRECT_SCENE_CHANNEL => {
                let data = parse_scene_data(payload)?;
                self.relay_scene(from, channel, &data, delivery);
            }
            CHAT_CHANNEL => return self.handle_chat(from, payload),
            EVENTS_CHANNEL => return self.handle_event(from, payload),
            ADMIN_CHANNEL => return self.handle_admin_request(from, payload),
            GET_CURRENT_OWNER_CHANNEL => return self.handle_ownership(from, payload, false),
            CHANGE_CURRENT_OWNER_CHANNEL => return self.handle_ownership(from, payload, true),
            REMOVE_CURRENT_OWNER_CHANNEL => return self.handle_release_ownership(from, payload),
            NET_ID_ASSIGN_CHANNEL => return self.handle_net_id(from, payload),
            LOAD_RESOURCE_CHANNEL => return self.handle_load_resource(from, payload),
            UNLOAD_RESOURCE_CHANNEL => return self.handle_unload_resource(from, payload),
            PRELOAD_READY_CHANNEL => return self.handle_preload_ready(from, payload),
            MODIFY_RESOURCE_CHANNEL => return self.handle_modify_resource(from, payload),
            CONTENT_SHARE_CHANNEL => return self.handle_content_share(from, payload),
            CAMERA_STATE_CHANNEL => return self.handle_camera_state(from, payload),
            CAMERA_POSITION_CHANNEL => return self.handle_camera_position(from, payload),
            basis_p2p::P2P_CHANNEL => return self.handle_p2p(from, payload),
            REGISTRY_CONTROL_CHANNEL => self.handle_registry(from, payload),
            PLUGIN_RELIABLE_CHANNEL..=PLUGIN_UNRELIABLE_CHANNEL => {
                return self.handle_plugin_message(from, payload)
            }
            STORAGE_CHANNEL => self.handle_storage(from, payload),
            STATISTICS_CHANNEL => return self.handle_statistics(from, payload),
            // Nothing on the server listens.
            SERVER_BOUND_CHANNEL => {}
            _ => return Err("unknown channel".into()),
        }
        Ok(())
    }

    // ---- sending

    fn send_reliable(&mut self, to: u16, channel: u8, payload: &[u8]) {
        self.net.send(to, channel, payload, RELIABLE_ORDERED);
    }

    fn broadcast_reliable_all(&mut self, channel: u8, payload: &[u8]) {
        for id in self.players() {
            self.send_reliable(id, channel, payload);
        }
    }

    fn broadcast_except(&mut self, from: u16, channel: u8, payload: &[u8]) {
        self.broadcast_as(from, channel, payload, RELIABLE_ORDERED);
    }

    /// Sends to everybody but `from`.
    fn broadcast_as(&mut self, from: u16, channel: u8, payload: &[u8], delivery: u8) {
        for id in self.players() {
            if id != from {
                self.net.send(id, channel, payload, delivery);
            }
        }
    }
}

pub fn run(config: ServerConfig) -> io::Result<()> {
    crate::crew::limit_threads();
    let mut server = Server::bind(config)?;
    server.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::packet::{self, CHANNELED_HEADER};

    /// Where the player with this id is.
    fn address(id: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 5000 + id))
    }

    /// What was sent, and to which player.
    pub(super) fn drain_outbox(server: &Server) -> Vec<(u16, Vec<u8>)> {
        let sent = server.net.take_sent().into_iter();
        sent.map(|(to, packet)| (to.port().wrapping_sub(5000), packet))
            .collect()
    }

    pub(super) fn add_peer(server: &mut Server, id: u16, did: &str) -> u16 {
        server.net.connect(id, address(id), &server.config);
        let mut peer = Peer::new(id);
        peer.authenticated = true;
        peer.verified = true;
        peer.admitted = u64::from(id);
        peer.did = did.into();
        server.peers.insert(id, peer);
        server.keys.ledger.arrive(id);
        id
    }

    /// Sends the LiteNetLib disconnect packet of `from`.
    pub(super) fn leave(server: &mut Server, from: u16) {
        let farewell = [&[packet::DISCONNECT][..], &[0; 8]].concat();
        hear(server, from, &farewell);
        assert!(!server.peers.contains_key(&from));
    }

    /// A datagram from a player.
    fn hear(server: &mut Server, from: u16, datagram: &[u8]) {
        server.handle_datagram(datagram, address(from)).unwrap();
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
        let addr = address(7);
        let mut query = vec![0u8; SERVER_INFO_MIN_REQUEST_BYTES];
        query[..4].copy_from_slice(&SERVER_INFO_QUERY_MAGIC.to_le_bytes());
        query[4..6].copy_from_slice(&SERVER_INFO_PROTOCOL_VERSION.to_le_bytes());
        query[6..8].copy_from_slice(&0x1234u16.to_le_bytes());
        server.handle_datagram(&query, addr).unwrap();
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, 7);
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

    fn quiet_server() -> Server {
        Server::bind(ServerConfig {
            port: 0,
            health_port: 0,
            control_socket: false,
            has_file_support: false,
            merge_hold_ms: 0.0,
            config_path: "does-not-exist/config.xml".into(),
            ..ServerConfig::default()
        })
        .unwrap()
    }

    fn server_with_admin_peer() -> (Server, u16) {
        let mut server = quiet_server();
        let admin = add_peer(&mut server, 1, "did:key:test");
        let store = &mut server.permissions;
        store.set_user_group("did:key:test", "admin", true);
        (server, admin)
    }

    /// An admin (`did:key:test`) and two ordinary players.
    pub(super) fn server_with_players() -> (Server, u16, u16, u16) {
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
        let unreliable = [packet::UNRELIABLE, ADMIN_CHANNEL, TOGGLE];
        let channeled = [packet::CHANNELED, 0, 0, ADMIN_CHANNEL * 4 + 2, TOGGLE];
        let merged = [&[packet::MERGED, 3, 0][..], &unreliable].concat();
        let compact = [packet::COMPACT_MERGED, ADMIN_CHANNEL, 1, TOGGLE];
        let compact_raw = [&[packet::COMPACT_MERGED, 0x40, 3][..], &unreliable].concat();
        let packets: [&[u8]; 5] = [&unreliable, &channeled, &merged, &compact, &compact_raw];
        for (index, packet) in packets.iter().enumerate() {
            hear(&mut server, addr, packet);
            assert!(
                !server.config.props_locked,
                "packet {index} reached the handler"
            );
            assert_eq!(server.peers[&addr].preauth_drops, index as u32 + 1);
        }
        let unload = [
            &[packet::UNRELIABLE, UNLOAD_RESOURCE_CHANNEL][..],
            &build_unload_resource(1, "w"),
        ]
        .concat();
        hear(&mut server, addr, &unload);
        assert!(server.resources.contains_key("w"));

        // The same packet works once the login is verified.
        server.peers.get_mut(&addr).unwrap().authenticated = true;
        hear(&mut server, addr, &unreliable);
        assert!(server.config.props_locked);
    }

    /// Unreliable datagrams sent to `to` on `channel`, without the two header bytes.
    fn unreliable_to(sent: &[(u16, Vec<u8>)], to: u16, channel: u8) -> Vec<Vec<u8>> {
        sent.iter()
            .filter(|(addr, p)| *addr == to && p[0] & 0x1F == packet::UNRELIABLE && p[1] == channel)
            .map(|(_, packet)| packet[2..].to_vec())
            .collect()
    }

    fn speak(server: &mut Server, from: u16) -> Vec<(u16, Vec<u8>)> {
        drain_outbox(server);
        hear(
            server,
            from,
            &[packet::UNRELIABLE, VOICE_CHANNEL, 5, 2, 0xAA, 0xBB],
        );
        drain_outbox(server)
    }

    #[test]
    fn voice_reaches_only_the_players_the_speaker_listed() {
        let (mut server, admin, alice, bob) = server_with_players();
        assert!(speak(&mut server, alice).is_empty(), "nobody is listed yet");

        let mut list = |channel: u8, body: &[u8]| {
            let packet = [&[packet::UNRELIABLE, channel], body].concat();
            hear(&mut server, alice, &packet);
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
        server
            .avatars
            .movements
            .insert(260, avatars::Movement::new(still));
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
        server.opus.own_bitrates.insert(3, 6_000);
        server.announce_mode.insert(3);
        server.full_quality.insert(3);
        server.remove_peer(bob);
        add_peer(&mut server, 3, "did:key:newcomer");
        assert!(server.peers[&alice].voice_recipients.is_empty());
        assert!(!server.opus.own_bitrates.contains_key(&3));
        assert!(!server.announce_mode.contains(&3) && !server.full_quality.contains(&3));
    }

    #[test]
    fn logins_in_progress_are_capped_per_network_except_on_loopback() {
        let (mut server, _) = server_with_admin_peer();
        server.config.max_pending_logins_per_address = 2;
        server.config.max_pending_logins = 3;
        let pend = |server: &mut Server, id: u16, endpoint: &str| {
            let addr: SocketAddr = endpoint.parse().unwrap();
            server.net.connect(id, addr, &server.config);
            server.peers.insert(id, Peer::new(id));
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
        server.access.allowlist.add("did:key:friend");
        server.access.ban_list.insert("did:key:foe".into());
        server.access.rejoin = Some(["did:key:here".to_string()].into());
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
            server.dispatch(alice, METADATA_CHANNEL, &[], RELIABLE_ORDERED);
            let warned = !sent_on(&server, alice, ADMIN_CHANNEL).is_empty();
            assert_eq!(warned, count == ERRORS_BEFORE_WARNING);
        }
        server.dispatch(alice, CHAT_CHANNEL, &[], RELIABLE_ORDERED);
        assert!(!server.peers.contains_key(&alice));
    }

    /// `(delivery, payload)` of the messages sent to `to` on `channel`.
    pub(super) fn received(server: &Server, to: u16, channel: u8) -> Vec<(u8, Vec<u8>)> {
        drain_outbox(server)
            .into_iter()
            .filter(|(addr, _)| *addr == to)
            .filter_map(|(_, p)| match p[0] & 0x1F {
                packet::UNRELIABLE if p[1] == channel => Some((UNRELIABLE, p[2..].to_vec())),
                packet::CHANNELED if p[3] / 4 == channel => {
                    Some((p[3] % 4, p[CHANNELED_HEADER..].to_vec()))
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn send(server: &mut Server, from: u16, channel: u8, payload: &[u8]) {
        server.dispatch(from, channel, payload, RELIABLE_ORDERED);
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

    pub(super) fn sent_on(server: &Server, to: u16, channel: u8) -> Vec<Vec<u8>> {
        drain_outbox(server)
            .into_iter()
            .filter(|(addr, p)| {
                *addr == to && p[0] & 0x1F == packet::CHANNELED && p[3] / 4 == channel
            })
            .map(|(_, p)| p[CHANNELED_HEADER..].to_vec())
            .collect()
    }
}
