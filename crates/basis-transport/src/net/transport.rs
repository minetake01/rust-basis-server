//! Connections over UDP, as LiteNetLib makes and keeps them.
//!
//! A connection has an id for as long as it lasts, and is only ever named by it. Its address is
//! something the transport knows about it, and can change.

use super::connect_guard::{ConnectGuard, COOKIE_BYTES};
use super::inbound::Inbound;
use super::merge::Merge;
use super::packet::{self, Part, CHANNELED_HEADER, FRAGMENT_HEADER, UNRELIABLE_HEADER};
use super::path_mtu::{self, PathMtu};
use super::peer_ids::PeerIds;
use super::reliable::{delivery::*, lane, split_lane};
use super::reliable::{Fragments, Receiver, RoundTrip, Sender};
use super::traffic::Traffic;
use crate::crew::Crew;
use basis_clock::Instant;
use basis_config::ServerConfig;
use basis_crypto::PacketCipher;
use basis_logging::{debug, info, warn};
use basis_status::Status;
use basis_wire::{Reader, WireResult};
use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// In the size of the address in a connection request: a cookie follows it.
const HAS_COOKIE: u8 = 0x80;
/// How often a disconnect is repeated.
const CLOSING_INTERVAL: Duration = Duration::from_millis(300);
/// How often to look for packets that have waited long enough.
const FLUSH_INTERVAL: Duration = Duration::from_millis(1);
/// For how long to put off repeating packets at most, see [`Transport::update`].
const REPEATS_WAIT: Duration = Duration::from_millis(150);
/// How many sockets share a port on Linux, see [`sockets_per_port`].
const SOCKETS: usize = 4;
/// LiteNetLib's `SocketBufferSize`. The system may give less.
const SOCKET_BUFFER_BYTES: usize = 32 * 1024 * 1024;

pub struct Connection {
    address: SocketAddr,
    connect_time: i64,
    number: u8,
    /// What the client calls this connection.
    remote_id: i32,
    last_seen: Instant,
    cipher: Option<PacketCipher>,
    /// A sealed packet has arrived, so the client has the key and seals everything.
    proven: bool,
    next_fragment_id: u16,
    senders: HashMap<u8, Sender>,
    receivers: HashMap<u8, Receiver>,
    fragments: Fragments,
    round_trip: RoundTrip,
    path: PathMtu,
    merge: Merge,
}

impl Connection {
    fn new(request: &Request<'_>, c: &ServerConfig) -> Self {
        let now = Instant::now();
        let mut fragments = Fragments::default();
        fragments.limit = megabytes(c.max_held_fragment_megabytes);
        Self {
            address: request.address,
            connect_time: request.connect_time,
            number: request.number,
            remote_id: request.remote_id,
            last_seen: now,
            cipher: None,
            proven: false,
            next_fragment_id: 0,
            senders: HashMap::new(),
            receivers: HashMap::new(),
            fragments,
            round_trip: RoundTrip::new(now),
            path: PathMtu::new(c, now),
            merge: Merge::default(),
        }
    }

    /// Sends a packet together with others that come soon. Not for what the transport itself has to
    /// say, as LiteNetLib expects that in packets of its own.
    fn post(&mut self, part: &Part<'_>, hold: Duration, out: &mut impl Out) {
        let (number, largest, to) = (self.number, self.path.size(), self.address);
        let send = &mut |data: &[u8]| out.put(data, to);
        self.merge.add(part, number, largest, send);
        if hold.is_zero() {
            self.merge.send(number, send);
        }
    }

    /// What [`Transport::update`] does for one client.
    fn update(
        &mut self,
        now: Instant,
        interval: Duration,
        hold: Duration,
        repeats: bool,
        out: &mut Batch<'_>,
    ) -> u64 {
        if let Some(sequence) = self.round_trip.tick(now, interval) {
            let mut ping = vec![packet::head(packet::PING, self.number)];
            ping.extend_from_slice(&sequence.to_le_bytes());
            out.put(&ping, self.address);
            self.fragments.drop_stale(now);
        }
        if let Some(size) = self.path.probe(now, self.sealing()) {
            let mut probe = vec![0; size];
            probe[0] = packet::head(packet::MTU_CHECK, self.number);
            let stated = (size as u32).to_le_bytes();
            probe[1..5].copy_from_slice(&stated);
            probe[size - 4..].copy_from_slice(&stated);
            if !out.wire.send(&probe, self.address) {
                self.path.give_up();
            }
        }
        if !repeats {
            return 0;
        }
        let delay = self.round_trip.resend_delay();
        let senders = self.senders.values_mut();
        let again: Vec<Vec<u8>> = senders
            .flat_map(|sender| sender.resend(now, delay))
            .collect();
        for packet in &again {
            self.post(&Part::Packet(packet), hold, out);
        }
        again.len() as u64
    }

    fn flush(&mut self, out: &mut impl Out) {
        let to = self.address;
        self.merge.send(self.number, &mut |data| out.put(data, to));
    }

    /// What the client's encryption adds to its answer to a probe.
    fn sealing(&self) -> usize {
        if self.proven {
            basis_crypto::PACKET_OVERHEAD
        } else {
            0
        }
    }
}

/// A connection the server has ended, until the client confirms it.
struct Closing {
    packet: Vec<u8>,
    connect_time: i64,
    repeat_at: Instant,
    until: Instant,
}

/// Somebody wants to connect.
pub struct Request<'a> {
    pub address: SocketAddr,
    /// What the client says about itself.
    pub data: &'a [u8],
    connect_time: i64,
    number: u8,
    remote_id: i32,
    cookie: &'a [u8],
}

impl<'a> Request<'a> {
    /// The error is the version of LiteNetLib's protocol, if that is the only thing wrong.
    fn read(data: &'a [u8], address: SocketAddr) -> WireResult<Result<Self, i32>> {
        let mut r = Reader::new(&data[1..]);
        let protocol = r.get_i32()?;
        if protocol != packet::PROTOCOL_ID {
            return Ok(Err(protocol));
        }
        let (connect_time, remote_id) = (r.get_i64()?, r.get_i32()?);
        let address_size = r.get_u8()?;
        r.get_bytes(usize::from(address_size & !HAS_COOKIE))?;
        let cookie = if address_size & HAS_COOKIE != 0 {
            r.get_bytes(COOKIE_BYTES)?
        } else {
            &[]
        };
        Ok(Ok(Self {
            address,
            data: r.get_bytes(r.remaining())?,
            connect_time,
            number: packet::connection_number(data),
            remote_id,
            cookie,
        }))
    }
}

/// What to do about a [`Request`].
#[derive(Debug, PartialEq, Eq)]
pub enum Screening {
    /// It has been dealt with.
    Ignore,
    Consider,
    /// Like `Consider`, once this connection from the same address is gone.
    Replace(u16),
}

/// What a datagram turned out to be, as far as the transport cannot deal with it.
pub enum Arrival<'a> {
    Nothing,
    Request(Request<'a>),
    /// About a direct connection between two players.
    Introduction(&'a [u8]),
    /// To be given to [`Transport::accept_part`] one by one.
    Parts(u16, Vec<Part<'a>>),
    /// The client has ended this connection.
    Left(u16),
}

pub struct Message {
    pub channel: u8,
    pub delivery: u8,
    pub payload: Vec<u8>,
}

/// Does this for each client, for many of them at the same time if there is much to do.
fn for_each<T: Send, R: Send>(
    crew: &mut Crew,
    jobs: Vec<T>,
    hurry: bool,
    wire: &Wire,
    run: impl Fn(T, &mut Batch<'_>) -> R + Sync,
) -> Vec<R> {
    crew.run(jobs, hurry, |jobs| {
        let mut out = Batch::new(wire);
        let done = jobs.into_iter().map(|job| run(job, &mut out)).collect();
        out.send();
        done
    })
}

/// The way to one client, see [`Transport::serve`].
pub struct Outlet<'a, 'b> {
    connection: &'a mut Connection,
    out: &'a mut Batch<'b>,
    hold: Duration,
    /// Channel and size of each message, if somebody wants to know.
    sent: Option<Vec<(u8, usize)>>,
}

impl Outlet<'_, '_> {
    /// Largest packet that gets through, as far as is known.
    pub fn largest_packet(&self) -> usize {
        self.connection.path.size()
    }

    /// Without a look at whether it gets through.
    pub fn send_unreliable(&mut self, channel: u8, payload: &[u8]) {
        if let Some(sent) = &mut self.sent {
            sent.push((channel, payload.len()));
        }
        let message = Part::Message(channel, payload);
        self.connection.post(&message, self.hold, self.out);
    }
}

/// Takes packets to be sent.
trait Out {
    fn put(&mut self, data: &[u8], to: SocketAddr);
}

/// At once.
impl Out for &Wire {
    fn put(&mut self, data: &[u8], to: SocketAddr) {
        self.send(data, to);
    }
}

/// Many packets for the system to send with one call, where it can do that.
struct Batch<'a> {
    wire: &'a Wire,
    data: Vec<u8>,
    /// Where each packet ends in `data`, and where it goes.
    packets: Vec<(usize, SocketAddr)>,
}

impl<'a> Batch<'a> {
    /// Most packets in one call.
    const MOST: usize = 64;

    fn new(wire: &'a Wire) -> Self {
        Self {
            wire,
            data: Vec::new(),
            packets: Vec::new(),
        }
    }

    fn send(&mut self) {
        let mut start = 0;
        let packets = self.packets.drain(..).map(|(end, to)| {
            let data = &self.data[start..end];
            start = end;
            (data, to)
        });
        self.wire.send_all(&packets.collect::<Vec<_>>());
        self.data.clear();
    }
}

impl Out for Batch<'_> {
    fn put(&mut self, data: &[u8], to: SocketAddr) {
        if !cfg!(all(target_os = "linux", not(test))) {
            self.wire.send(data, to);
            return;
        }
        self.data.extend_from_slice(data);
        self.packets.push((self.data.len(), to));
        if self.packets.len() == Self::MOST {
            self.send();
        }
    }
}

/// The way out.
struct Wire {
    /// See [`sockets_per_port`].
    sockets: Vec<UdpSocket>,
    /// The same port for IPv6, if this machine has it.
    sockets_v6: Vec<UdpSocket>,
    status: Arc<Status>,
    /// Test-only capture of outgoing datagrams, so unit tests do not need a real UDP path
    /// (some sandboxes forbid UDP send entirely, which otherwise fails layout tests).
    #[cfg(test)]
    outbox: Mutex<Vec<(SocketAddr, Vec<u8>)>>,
}

impl Wire {
    /// Each thread sends with another one, so that they do not get in each other's way.
    #[cfg(any(not(test), target_os = "linux"))]
    fn socket(&self, v6: bool) -> Option<&UdpSocket> {
        let sockets = if v6 { &self.sockets_v6 } else { &self.sockets };
        let thread = rayon::current_thread_index().unwrap_or(0);
        sockets.get(thread % sockets.len().max(1))
    }

    /// Whether the system took the packet.
    fn send(&self, data: &[u8], to: SocketAddr) -> bool {
        let counters = &self.status.counters;
        counters.tx_packets.fetch_add(1, Relaxed);
        counters.tx_bytes.fetch_add(data.len() as u64, Relaxed);
        self.put_on_the_wire(data, to)
    }

    #[cfg(test)]
    fn put_on_the_wire(&self, data: &[u8], to: SocketAddr) -> bool {
        self.outbox.lock().unwrap().push((to, data.to_vec()));
        true
    }

    #[cfg(not(test))]
    fn put_on_the_wire(&self, data: &[u8], to: SocketAddr) -> bool {
        let Some(socket) = self.socket(to.is_ipv6()) else {
            return false;
        };
        let sent = socket.send_to(data, to);
        if let Err(e) = &sent {
            // Reliable packets are repeated, and an address nobody answers from times out.
            debug!("sending to {to} failed: {e}");
            self.status.counters.send_failures.fetch_add(1, Relaxed);
        }
        sent.is_ok()
    }

    #[cfg(not(target_os = "linux"))]
    fn send_all(&self, packets: &[(&[u8], SocketAddr)]) {
        for (data, to) in packets {
            self.send(data, *to);
        }
    }

    /// At most [`Batch::MOST`] packets.
    #[cfg(target_os = "linux")]
    fn send_all(&self, packets: &[(&[u8], SocketAddr)]) {
        use std::os::fd::AsRawFd;
        let counters = &self.status.counters;
        for v6 in [false, true] {
            let Some(socket) = self.socket(v6) else {
                continue;
            };
            let mine = packets.iter().filter(|(_, to)| to.is_ipv6() == v6);
            let (mut to, mut parts) = (Vec::new(), Vec::new());
            for (data, address) in mine {
                to.push(socket2::SockAddr::from(*address));
                parts.push(libc::iovec {
                    iov_base: data.as_ptr().cast_mut().cast(),
                    iov_len: data.len(),
                });
            }
            let headers = to.iter().zip(&mut parts).map(|(to, part)| {
                // SAFETY: zeroes are valid, as it is numbers and pointers.
                let mut header: libc::mmsghdr = unsafe { std::mem::zeroed() };
                header.msg_hdr.msg_name = to.as_ptr().cast_mut().cast();
                header.msg_hdr.msg_namelen = to.len();
                header.msg_hdr.msg_iov = part;
                header.msg_hdr.msg_iovlen = 1;
                header
            });
            let mut headers: Vec<libc::mmsghdr> = headers.collect();
            let mut rest = &mut headers[..];
            while !rest.is_empty() {
                // SAFETY: each header names an address and a packet that outlive the call, which
                // only reads them.
                let sent = unsafe {
                    let count = rest.len() as libc::c_uint;
                    libc::sendmmsg(socket.as_raw_fd(), rest.as_mut_ptr(), count, 0)
                };
                let mut done = usize::try_from(sent).unwrap_or(0);
                let bytes = rest[..done].iter().map(|header| u64::from(header.msg_len));
                counters.tx_bytes.fetch_add(bytes.sum(), Relaxed);
                counters.tx_packets.fetch_add(done as u64, Relaxed);
                if done == 0 {
                    // The first one is what it could not send.
                    debug!("sending failed: {}", io::Error::last_os_error());
                    counters.send_failures.fetch_add(1, Relaxed);
                    done = 1;
                }
                rest = &mut rest[done..];
            }
        }
    }
}

pub struct Transport {
    wire: Wire,
    /// How long a packet may wait for others to the same client.
    hold: Duration,
    /// When to look for packets that have waited long enough.
    next_flush: Instant,
    last_repeats: Instant,
    /// When the datagram arrived that is being handled. What is passed on because of it has waited
    /// since then.
    pub heard: Option<Instant>,
    /// There is more to do than time for it, so others should help early.
    pub hurry: bool,
    serving: Crew,
    flushing: Crew,
    updating: Crew,
    connections: HashMap<u16, Connection>,
    addresses: HashMap<SocketAddr, u16>,
    ids: PeerIds,
    guard: ConnectGuard,
    closing: HashMap<SocketAddr, Closing>,
    pub traffic: Traffic,
}

/// As a limit in bytes; zero or less means none.
fn megabytes(count: i32) -> usize {
    match count {
        1.. => count as usize * 1024 * 1024,
        _ => usize::MAX,
    }
}

fn milliseconds(count: i32) -> Duration {
    Duration::from_millis(count.max(0) as u64)
}

fn now_ticks() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_nanos() as i64 / 100)
}

/// Like C#, goes on without IPv6 if it cannot be had. An address given for IPv4 alone means just
/// that one.
fn bind_v6(c: &ServerConfig, port: u16) -> Vec<UdpSocket> {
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
        return Vec::new();
    };
    if !c.ipv6_enabled {
        return Vec::new();
    }
    match bind_group(SocketAddr::from((ip, port))) {
        Ok(sockets) => {
            info!("  IPv6 bind: [{ip}]");
            sockets
        }
        Err(e) => {
            warn!("Not listening on IPv6: {e}");
            Vec::new()
        }
    }
}

/// How many sockets share a port. Each has a buffer of its own in the system, which may not give more
/// than 200 KB, and a thread that reads it. All packets of a client arrive at the same one.
fn sockets_per_port() -> usize {
    let shared = cfg!(all(
        target_os = "linux",
        not(any(test, feature = "virtual-time"))
    ));
    let processors = std::thread::available_parallelism().map_or(1, |count| count.get());
    if shared && processors > 2 {
        SOCKETS
    } else {
        1
    }
}

fn bind_group(address: SocketAddr) -> io::Result<Vec<UdpSocket>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let open = |address: SocketAddr, shared: bool| -> io::Result<UdpSocket> {
        let domain = Domain::for_address(address);
        let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
        if address.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        #[cfg(target_os = "linux")]
        if shared {
            socket.set_reuse_port(true)?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = shared;
        socket.bind(&address.into())?;
        Ok(socket.into())
    };
    // Fails if anybody else has the port, which shared sockets would not notice.
    let first = open(address, false)?;
    let count = sockets_per_port();
    if count == 1 {
        return Ok(vec![first]);
    }
    let address = first.local_addr()?;
    drop(first);
    (0..count).map(|_| open(address, true)).collect()
}

impl Transport {
    pub fn bind(c: &ServerConfig, status: Arc<Status>) -> io::Result<Self> {
        let address = format!("{}:{}", c.bind, c.port);
        let address = address.to_socket_addrs()?.next();
        let address = address.ok_or(io::ErrorKind::AddrNotAvailable)?;
        let sockets = bind_group(address)?;
        for socket in &sockets {
            if let Err(e) = path_mtu::forbid_fragments(socket) {
                warn!("Packets may be cut up on the way: {e}");
            }
        }
        let sockets_v6 = bind_v6(c, sockets[0].local_addr()?.port());
        for socket in sockets.iter().chain(&sockets_v6) {
            let socket = socket2::SockRef::from(socket);
            let larger = socket
                .set_recv_buffer_size(SOCKET_BUFFER_BYTES)
                .and_then(|()| socket.set_send_buffer_size(SOCKET_BUFFER_BYTES));
            if let Err(e) = larger {
                debug!("the buffers of the socket stay as they are: {e}");
            }
        }
        Ok(Self {
            wire: Wire {
                sockets,
                sockets_v6,
                status,
                #[cfg(test)]
                outbox: Mutex::new(Vec::new()),
            },
            hold: Duration::try_from_secs_f32(c.merge_hold_ms / 1000.0).unwrap_or_default(),
            next_flush: Instant::now(),
            last_repeats: Instant::now(),
            heard: None,
            hurry: false,
            serving: Crew::default(),
            flushing: Crew::default(),
            updating: Crew::default(),
            connections: HashMap::new(),
            addresses: HashMap::new(),
            ids: PeerIds::default(),
            guard: ConnectGuard::default(),
            closing: HashMap::new(),
            traffic: Traffic::default(),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.wire.sockets[0].local_addr()
    }

    /// Starts to receive.
    pub fn listen(&self) -> io::Result<Inbound> {
        let sockets = self.wire.sockets.iter().chain(&self.wire.sockets_v6);
        Inbound::start(
            sockets
                .map(UdpSocket::try_clone)
                .collect::<Result<_, _>>()?,
        )
    }

    // ---- connections

    /// Where a connection comes from. It has to exist.
    pub fn address(&self, id: u16) -> SocketAddr {
        self.connections[&id].address
    }

    /// Whether to go on with a request. `busy` means that many logins are unfinished.
    pub fn screen(&mut self, request: &Request<'_>, busy: bool, c: &ServerConfig) -> Screening {
        let (address, time) = (request.address, request.connect_time);
        let mut screening = Screening::Consider;
        if let Some(&id) = self.addresses.get(&address) {
            let former = self.connections[&id].connect_time;
            if former == time {
                self.send_accept(request, id);
                return Screening::Ignore;
            }
            // LiteNetLib: an older request is a stray, a newer one replaces the connection.
            if time < former {
                return Screening::Ignore;
            }
            screening = Screening::Replace(id);
        } else {
            let closing = self.closing.get(&address);
            if closing.is_some_and(|closing| time < closing.connect_time) {
                return Screening::Ignore;
            }
            let now = Instant::now();
            if self.guard.needs_cookie(c, busy, now)
                && !self.guard.is_valid(request.cookie, address, time, now)
            {
                let cookie = self.guard.cookie(address, time, now);
                let head = [packet::CONNECT_COOKIE];
                let challenge = [&head[..], &time.to_le_bytes(), &cookie].concat();
                self.send_raw(&challenge, address);
                return Screening::Ignore;
            }
            if !self.guard.admit(address.ip(), c, now) {
                return Screening::Ignore;
            }
        }
        self.closing.remove(&address);
        screening
    }

    /// Makes a connection. `None` if there is no id left for it.
    pub fn accept(&mut self, request: &Request<'_>, c: &ServerConfig) -> Option<u16> {
        let id = self.ids.allocate(Instant::now())?;
        self.insert(id, Connection::new(request, c));
        self.send_accept(request, id);
        Some(id)
    }

    fn insert(&mut self, id: u16, connection: Connection) {
        self.addresses.insert(connection.address, id);
        self.connections.insert(id, connection);
        self.wire.status.visitors.fetch_add(1, Relaxed);
    }

    fn send_accept(&self, request: &Request<'_>, id: u16) {
        let head = [packet::head(packet::CONNECT_ACCEPT, request.number)];
        let time = request.connect_time.to_le_bytes();
        let id = i32::from(id).to_le_bytes();
        let packet = [&head[..], &time, &[request.number, 0], &id].concat();
        self.send_raw(&packet, request.address);
    }

    /// Turns a request down; `payload` says why.
    pub fn refuse(&mut self, request: &Request<'_>, payload: &[u8], c: &ServerConfig) {
        let (number, time) = (request.number, request.connect_time);
        self.close(request.address, number, time, payload, c);
    }

    /// Tells a client that its connection is over; `payload` says why. The connection is there
    /// until [`Self::forget`].
    pub fn disconnect(&mut self, id: u16, payload: &[u8], c: &ServerConfig) {
        if let Some(connection) = self.connections.get_mut(&id) {
            connection.flush(&mut &self.wire);
            let (number, time) = (connection.number, connection.connect_time);
            let address = connection.address;
            self.close(address, number, time, payload, c);
        }
    }

    fn close(
        &mut self,
        address: SocketAddr,
        number: u8,
        connect_time: i64,
        payload: &[u8],
        c: &ServerConfig,
    ) {
        let head = [packet::head(packet::DISCONNECT, number)];
        let packet = [&head[..], &connect_time.to_le_bytes(), payload].concat();
        self.send_raw(&packet, address);
        let linger = match c.shutdown_linger_ms {
            linger @ 1.. => linger,
            _ => c.disconnect_timeout_ms,
        };
        let now = Instant::now();
        let closing = Closing {
            packet,
            connect_time,
            repeat_at: now + CLOSING_INTERVAL,
            until: now + milliseconds(linger),
        };
        self.closing.insert(address, closing);
    }

    /// Drops all that is known of a connection. Its id may be given to another one later.
    pub fn forget(&mut self, id: u16) {
        if let Some(connection) = self.connections.remove(&id) {
            self.addresses.remove(&connection.address);
            self.wire.status.visitors.fetch_sub(1, Relaxed);
            self.ids.release(id, Instant::now());
        }
    }

    /// From now on the client seals what it sends with this key.
    pub fn expect_sealed(&mut self, id: u16, key: &[u8; 32]) {
        if let Some(connection) = self.connections.get_mut(&id) {
            connection.cipher = Some(PacketCipher::new(key));
        }
    }

    /// Whether a connection has been silent for too long, or takes too much memory.
    pub fn is_stale(&self, id: u16, now: Instant, c: &ServerConfig) -> bool {
        self.connections.get(&id).is_some_and(|connection| {
            let queued = connection.senders.values().map(Sender::queued_bytes);
            now.duration_since(connection.last_seen) > milliseconds(c.disconnect_timeout_ms)
                || connection.fragments.exceeded()
                || queued.sum::<usize>() > megabytes(c.max_queued_reliable_megabytes)
        })
    }

    /// Takes over changed limits for connections there are.
    pub fn apply_limits(&mut self, c: &ServerConfig) {
        for connection in self.connections.values_mut() {
            connection.fragments.limit = megabytes(c.max_held_fragment_megabytes);
        }
    }

    // ---- receiving

    /// Decrypts a datagram in place. `false` if it is to be ignored.
    pub fn unseal(&mut self, datagram: &mut Vec<u8>, from: SocketAddr) -> bool {
        let id = self.addresses.get(&from);
        let Some(connection) = id.and_then(|id| self.connections.get_mut(id)) else {
            return true;
        };
        let Some(cipher) = &mut connection.cipher else {
            return true;
        };
        // A failed attempt destroys it.
        let before = (!connection.proven).then(|| datagram.clone());
        if cipher.open(datagram) {
            connection.proven = true;
            return true;
        }
        if let Some(before) = before {
            *datagram = before;
        }
        // C# `BasisPeerCipherLayer`: the client seals nothing before it has the challenge. Until
        // then its connection retries and acks must get through, or one lost packet ends the login.
        match packet::kind(datagram) {
            None
            | Some(
                packet::UNRELIABLE | packet::CHANNELED | packet::MERGED | packet::COMPACT_MERGED,
            ) => false,
            Some(packet::SHUTDOWN_OK) => true,
            Some(_) => !connection.proven,
        }
    }

    pub fn receive<'a>(
        &mut self,
        data: &'a [u8],
        from: SocketAddr,
        c: &ServerConfig,
    ) -> WireResult<Arrival<'a>> {
        if !packet::is_well_formed(data) {
            return Ok(Arrival::Nothing);
        }
        let kind = data[0] & 0x1F;
        if kind == packet::NAT_MESSAGE {
            // From a socket of its own, so from no address we know.
            return Ok(Arrival::Introduction(&data[1..]));
        }
        if kind == packet::CONNECT_REQUEST {
            return Ok(match Request::read(data, from)? {
                Ok(request) => Arrival::Request(request),
                Err(protocol) => {
                    let own = packet::PROTOCOL_ID;
                    warn!("{from} uses LiteNetLib protocol {protocol}, expected {own}");
                    self.send_raw(&[packet::INVALID_PROTOCOL], from);
                    Arrival::Nothing
                }
            });
        }
        let id = self.addresses.get(&from).copied();
        let Some((id, connection)) = id.and_then(|id| Some((id, self.connections.get_mut(&id)?)))
        else {
            self.receive_from_stranger(kind, data, from, c);
            return Ok(Arrival::Nothing);
        };
        connection.last_seen = Instant::now();
        let number = packet::connection_number(data);
        if number != connection.number {
            let expected = connection.number;
            debug!("connection number mismatch from {from}: {number} != {expected}");
            return Ok(Arrival::Nothing);
        }
        match kind {
            packet::UNRELIABLE | packet::CHANNELED | packet::ACK => {
                return Ok(Arrival::Parts(id, vec![Part::Packet(data)]));
            }
            packet::MERGED => return Ok(Arrival::Parts(id, packet::split_merged(data))),
            packet::COMPACT_MERGED => return Ok(Arrival::Parts(id, packet::split_compact(data))),
            packet::PING => {
                let head = [packet::head(packet::PONG, number)];
                let time = now_ticks().to_le_bytes();
                self.send_raw(&[&head[..], &data[1..3], &time].concat(), from);
            }
            packet::PONG => {
                let sequence = u16::from_le_bytes([data[1], data[2]]);
                connection.round_trip.pong(sequence, Instant::now());
            }
            packet::DISCONNECT => {
                if data[1..9] == connection.connect_time.to_le_bytes() {
                    self.send_raw(&[packet::SHUTDOWN_OK], from);
                    return Ok(Arrival::Left(id));
                }
            }
            // The client tries whether larger packets get through; one that did is sent back.
            packet::MTU_CHECK if packet::probe_size(data).is_some() => {
                connection.path.heard_probe();
                let mut answer = data.to_vec();
                answer[0] = answer[0] & 0xE0 | packet::MTU_OK;
                self.send_raw(&answer, from);
            }
            packet::MTU_OK => {
                if let Some(size) = packet::probe_size(data) {
                    connection.path.confirm(size, connection.sealing());
                }
            }
            // The other side does not know this connection. It is asked once more, in case only the
            // address is new to it.
            packet::PEER_NOT_FOUND => match data {
                [_] => {
                    connection.path.reset(c);
                    let head = [packet::PEER_NOT_FOUND];
                    let time = connection.connect_time.to_le_bytes();
                    let id = connection.remote_id.to_le_bytes();
                    let question = [&head[..], &time, &[connection.number, 1], &id].concat();
                    self.send_raw(&question, from);
                }
                [_, 1] => return Ok(Arrival::Left(id)),
                _ => {}
            },
            packet::SHUTDOWN_OK | packet::MTU_CHECK => {}
            other => debug!("unhandled property {other} from {from}"),
        }
        Ok(Arrival::Nothing)
    }

    /// A packet from an address without a connection.
    fn receive_from_stranger(&mut self, kind: u8, data: &[u8], addr: SocketAddr, c: &ServerConfig) {
        match kind {
            packet::SHUTDOWN_OK if self.closing.remove(&addr).is_some() => {}
            // The client repeats it until it hears this.
            packet::DISCONNECT => self.send_raw(&[packet::SHUTDOWN_OK], addr),
            _ if self.closing.contains_key(&addr) => {}
            // LiteNetLib also answers two bytes. That is what this answer is, so two servers could be
            // made to send it to each other forever.
            packet::PEER_NOT_FOUND if data.len() > 2 => {
                if !self.move_connection(data, addr, c) {
                    self.send_raw(&[packet::PEER_NOT_FOUND, 1], addr);
                }
            }
            // Either the connection is over, or the player has a new address and will say so.
            packet::UNRELIABLE
            | packet::CHANNELED
            | packet::ACK
            | packet::PING
            | packet::PONG
            | packet::MTU_CHECK
            | packet::MTU_OK
            | packet::MERGED
            | packet::COMPACT_MERGED
            | packet::SHUTDOWN_OK
            | packet::EMPTY => self.send_raw(&[packet::PEER_NOT_FOUND], addr),
            _ => {}
        }
    }

    /// A player whose address changed, say from Wi-Fi to mobile, names the connection it had. Where
    /// logins are signed, only a client that has proven to hold the key can be moved.
    fn move_connection(&mut self, data: &[u8], addr: SocketAddr, c: &ServerConfig) -> bool {
        if data.len() != 15 {
            return false;
        }
        let mut r = Reader::new(&data[1..]);
        let (Ok(connect_time), Ok(number), Ok(changed), Ok(id)) =
            (r.get_i64(), r.get_u8(), r.get_u8(), r.get_i32())
        else {
            return false;
        };
        let id = u16::try_from(id).ok();
        let known = id.and_then(|id| Some((id, self.connections.get_mut(&id)?)));
        let known = known.filter(|(_, connection)| {
            connection.connect_time == connect_time && connection.number == number
        });
        let Some((id, connection)) = known.filter(|_| changed == 1 && c.allow_address_change)
        else {
            return false;
        };
        if connection.cipher.is_none() || connection.proven {
            self.addresses.remove(&connection.address);
            self.addresses.insert(addr, id);
            connection.address = addr;
            connection.path.reset(c);
        }
        true
    }

    /// Deals with a part of a packet and returns the messages it completes. Whoever handles one of
    /// them may end the connection; what still comes after it is then ignored.
    pub fn accept_part(&mut self, id: u16, part: &Part<'_>) -> Vec<Message> {
        let Some(connection) = self.connections.get_mut(&id) else {
            return Vec::new();
        };
        let unreliable = |channel, payload: &[u8]| {
            vec![Message {
                channel,
                delivery: UNRELIABLE,
                payload: payload.to_vec(),
            }]
        };
        let data = match *part {
            Part::Message(channel, payload) => return unreliable(channel, payload),
            Part::Packet(data) => data,
        };
        match packet::kind(data) {
            Some(packet::UNRELIABLE) if data.len() >= UNRELIABLE_HEADER => {
                unreliable(data[1], &data[UNRELIABLE_HEADER..])
            }
            Some(packet::CHANNELED) if data.len() >= CHANNELED_HEADER => {
                self.receive_channeled(id, data)
            }
            Some(packet::ACK) if data.len() >= CHANNELED_HEADER => {
                let sequence = u16::from_le_bytes([data[1], data[2]]);
                if let Some(sender) = connection.senders.get_mut(&data[3]) {
                    sender.acknowledge(sequence, &data[CHANNELED_HEADER..]);
                    let next = sender.send_queued(Instant::now());
                    for packet in next {
                        connection.post(&Part::Packet(&packet), self.hold, &mut &self.wire);
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn receive_channeled(&mut self, id: u16, data: &[u8]) -> Vec<Message> {
        let Some(connection) = self.connections.get_mut(&id) else {
            return Vec::new();
        };
        let (sequence, lane) = (u16::from_le_bytes([data[1], data[2]]), data[3]);
        let receiver = connection.receivers.entry(lane);
        let receiver = receiver.or_insert_with(|| Receiver::new(lane));
        let received = receiver.receive(sequence, data);
        let now = Instant::now();
        let (channel, delivery) = split_lane(lane);
        let whole = received.deliver.iter();
        let whole = whole.filter_map(|packet| connection.fragments.accept(packet, now));
        let messages = whole.map(|payload| Message {
            channel,
            delivery,
            payload,
        });
        let messages = messages.collect();
        if let Some((sequence, bits)) = received.ack {
            let head = [packet::head(packet::ACK, connection.number)];
            let ack = [&head[..], &sequence.to_le_bytes(), &[lane], &bits].concat();
            connection.post(&Part::Packet(&ack), self.hold, &mut &self.wire);
        }
        messages
    }

    // ---- as time goes by

    /// Pings every client, repeats what was not acknowledged in time and forgets stale fragments.
    /// Returns how many packets were repeated.
    /// While the server is `behind`, what has arrived may well acknowledge what seems to be lost. To
    /// repeat that would only make for more to read, so it is put off, but not for long.
    pub fn update(&mut self, now: Instant, behind: bool, c: &ServerConfig) -> u64 {
        let interval = milliseconds(c.ping_interval_ms);
        let repeats = !behind || now.duration_since(self.last_repeats) >= REPEATS_WAIT;
        if repeats {
            self.last_repeats = now;
        }
        let (hold, wire) = (self.hold, &self.wire);
        let connections = self.connections.values_mut().collect();
        let resends = for_each(
            &mut self.updating,
            connections,
            self.hurry,
            wire,
            |connection, out| connection.update(now, interval, hold, repeats, out),
        );
        resends.into_iter().sum()
    }

    pub fn repeat_disconnects(&mut self, now: Instant) {
        self.closing.retain(|_, closing| now < closing.until);
        let mut due = Vec::new();
        for (address, closing) in &mut self.closing {
            if now >= closing.repeat_at {
                closing.repeat_at = now + CLOSING_INTERVAL;
                due.push((*address, closing.packet.clone()));
            }
        }
        for (address, packet) in due {
            self.send_raw(&packet, address);
        }
    }

    // ---- sending

    /// Sends with any of LiteNetLib's delivery methods.
    pub fn send(&mut self, to: u16, channel: u8, payload: &[u8], delivery: u8) {
        if delivery == UNRELIABLE {
            let largest = self.largest_packet(to).unwrap_or(0);
            if payload.len() + UNRELIABLE_HEADER <= largest {
                self.send_unreliable(to, channel, payload);
            }
        } else if let Err(e) = self.send_channeled(to, channel, payload, delivery) {
            debug!("message on channel {channel} to player {to} not sent: {e}");
        }
    }

    /// Without a look at whether it gets through.
    pub fn send_unreliable(&mut self, to: u16, channel: u8, payload: &[u8]) {
        if let Some(connection) = self.connections.get_mut(&to) {
            self.traffic.send(channel, payload.len());
            let message = Part::Message(channel, payload);
            connection.post(&message, self.hold, &mut &self.wire);
            if let Some(heard) = self.heard {
                connection.merge.heard(heard);
            }
        }
    }

    /// Sends what has waited long enough. Returns when to look again, if anybody is there.
    pub fn flush(&mut self, now: Instant) -> Option<Instant> {
        if self.hold.is_zero() || self.connections.is_empty() {
            return None;
        }
        if now >= self.next_flush {
            let (hold, mut next) = (self.hold, now + self.hold);
            let waited = |connection: &&mut Connection| {
                let Some(since) = connection.merge.since() else {
                    return false;
                };
                let over = since + hold <= now;
                if !over {
                    next = next.min(since + hold);
                }
                over
            };
            let due = self.connections.values_mut().filter(waited).collect();
            for_each(
                &mut self.flushing,
                due,
                self.hurry,
                &self.wire,
                |connection, out| connection.flush(out),
            );
            // A little later more of them can go at once.
            self.next_flush = next.max(now + FLUSH_INTERVAL);
        }
        Some(self.next_flush)
    }

    /// Lets `serve` send to each client for whom there is `work`, to many of them at the same time.
    pub fn serve<T: Send, R: Send>(
        &mut self,
        mut work: impl FnMut(u16) -> Option<T>,
        serve: impl Fn(T, &mut Outlet<'_, '_>) -> R + Sync,
    ) -> Vec<R> {
        let (hold, wire, recording) = (self.hold, &self.wire, self.traffic.recording);
        let connections = self.connections.iter_mut();
        let jobs: Vec<(T, &mut Connection)> = connections
            .filter_map(|(id, connection)| Some((work(*id)?, connection)))
            .collect();
        let run = |(work, connection): (T, &mut Connection), out: &mut Batch<'_>| {
            let mut outlet = Outlet {
                connection,
                out,
                hold,
                sent: recording.then(Vec::new),
            };
            (serve(work, &mut outlet), outlet.sent)
        };
        let done = for_each(&mut self.serving, jobs, self.hurry, wire, run);
        let count = |(result, sent): (R, Option<Vec<(u8, usize)>>)| {
            for (channel, bytes) in sent.into_iter().flatten() {
                self.traffic.send(channel, bytes);
            }
            result
        };
        done.into_iter().map(count).collect()
    }

    fn send_channeled(
        &mut self,
        to: u16,
        channel: u8,
        payload: &[u8],
        delivery: u8,
    ) -> Result<(), String> {
        let connection = self.connections.get_mut(&to).ok_or("peer vanished")?;
        self.traffic.send(channel, payload.len());
        let lane = lane(channel, delivery);
        // The sender fills in the sequence once the packet enters its window.
        let head = packet::head(packet::CHANNELED, connection.number);
        let header = [head, 0, 0, lane];
        let mtu = connection.path.size();
        let max_payload = mtu - CHANNELED_HEADER;
        let sender = connection.senders.entry(lane);
        let sender = sender.or_insert_with(|| Sender::new(lane));
        if payload.len() <= max_payload {
            sender.push([&header[..], payload].concat());
        } else {
            if !matches!(delivery, RELIABLE_UNORDERED | RELIABLE_ORDERED) {
                return Err(format!("{} bytes cannot be sent sequenced", payload.len()));
            }
            let chunks = payload.chunks(max_payload - FRAGMENT_HEADER);
            let total = u16::try_from(chunks.len()).map_err(|_| "message too large")?;
            let id = connection.next_fragment_id;
            connection.next_fragment_id = id.wrapping_add(1);
            for (part, chunk) in chunks.enumerate() {
                let mut packet = Vec::with_capacity(mtu);
                packet.extend_from_slice(&header);
                packet[0] |= packet::FRAGMENTED;
                packet.extend_from_slice(&id.to_le_bytes());
                packet.extend_from_slice(&(part as u16).to_le_bytes());
                packet.extend_from_slice(&total.to_le_bytes());
                packet.extend_from_slice(chunk);
                sender.push(packet);
            }
        }
        for packet in sender.send_queued(Instant::now()) {
            connection.post(&Part::Packet(&packet), self.hold, &mut &self.wire);
        }
        Ok(())
    }

    /// Tells two players' sockets about each other.
    pub fn send_introduction(&self, to: SocketAddr, message: &[u8]) {
        self.send_raw(&[&[packet::NAT_MESSAGE][..], message].concat(), to);
    }

    /// Largest packet that gets through to a client, as far as is known.
    pub fn largest_packet(&self, to: u16) -> Option<usize> {
        self.connections.get(&to).map(|c| c.path.size())
    }

    /// Packets for a client on one lane that have not been sent even once.
    pub fn waiting(&self, to: u16, channel: u8, delivery: u8) -> usize {
        let connection = self.connections.get(&to);
        let sender = connection.and_then(|c| c.senders.get(&lane(channel, delivery)));
        sender.map_or(0, Sender::waiting)
    }

    /// Packets no client has acknowledged yet.
    pub fn unacknowledged(&self) -> usize {
        let senders = self.connections.values().flat_map(|c| c.senders.values());
        senders.map(Sender::len).sum()
    }

    /// Sends a datagram as it is.
    pub fn send_raw(&self, data: &[u8], to: SocketAddr) {
        self.wire.send(data, to);
    }
}

/// What the tests of the server need of it.
#[cfg(test)]
impl Transport {
    pub fn take_sent(&self) -> Vec<(SocketAddr, Vec<u8>)> {
        std::mem::take(&mut *self.wire.outbox.lock().unwrap())
    }

    /// Makes a connection with this very id.
    pub fn connect(&mut self, id: u16, address: SocketAddr, c: &ServerConfig) {
        let request = Request {
            address,
            data: &[],
            connect_time: 0,
            number: 0,
            remote_id: 0,
            cookie: &[],
        };
        self.insert(id, Connection::new(&request, c));
    }

    pub fn drop_queues(&mut self, id: u16) {
        self.connections.get_mut(&id).unwrap().senders.clear();
    }
}

/// What a client sends from its new address once told that nobody knows it there.
#[cfg(test)]
pub fn moved(connect_time: i64, number: u8, id: i32) -> Vec<u8> {
    let head = [packet::PEER_NOT_FOUND];
    let time = connect_time.to_le_bytes();
    [&head[..], &time, &[number, 1], &id.to_le_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: u16 = 2;
    /// Some channel.
    const CHANNEL: u8 = 18;
    const LANE: u8 = CHANNEL * 4 + RELIABLE_ORDERED;

    fn client() -> SocketAddr {
        "127.0.0.1:5002".parse().unwrap()
    }

    fn connected() -> (Transport, ServerConfig) {
        let c = ServerConfig {
            port: 0,
            bind: "127.0.0.1".into(),
            merge_hold_ms: 0.0,
            ..ServerConfig::default()
        };
        let status = Arc::new(Status::new("", 1));
        let mut net = Transport::bind(&c, status).unwrap();
        net.connect(ID, client(), &c);
        (net, c)
    }

    fn connection(net: &mut Transport) -> &mut Connection {
        net.connections.get_mut(&ID).unwrap()
    }

    /// What the messages in a datagram from the client say.
    fn hear(net: &mut Transport, data: &[u8]) -> Vec<Vec<u8>> {
        let c = ServerConfig::default();
        let Arrival::Parts(ID, parts) = net.receive(data, client(), &c).unwrap() else {
            panic!("nothing in {data:?}");
        };
        let messages = parts.iter().flat_map(|part| net.accept_part(ID, part));
        messages.map(|message| message.payload).collect()
    }

    fn channeled(sequence: u16, text: &[u8]) -> Vec<u8> {
        let [low, high] = sequence.to_le_bytes();
        [&[packet::CHANNELED, low, high, LANE], text].concat()
    }

    #[test]
    fn the_accept_matches_the_observed_one() {
        // The reference C# server's accept for connect time 0x08df31070e8b025a.
        let (mut net, c) = connected();
        let time = [0x5a, 0x02, 0x8b, 0x0e, 0x07, 0x31, 0xdf, 0x08];
        let request = [
            &[packet::CONNECT_REQUEST, 14, 0, 0, 0][..],
            &time,
            &[0; 4],
            &[16],
            &[0; 16],
        ];
        let from = "127.0.0.1:7".parse().unwrap();
        let request = request.concat();
        let Ok(Arrival::Request(request)) = net.receive(&request, from, &c) else {
            panic!();
        };
        assert_eq!(net.screen(&request, false, &c), Screening::Consider);
        assert_eq!(net.accept(&request, &c), Some(0));
        let accept = hex::encode(&net.take_sent()[0].1);
        assert_eq!(accept, "065a028b0e0731df08000000000000");
        assert_eq!(net.screen(&request, false, &c), Screening::Ignore);
        let again = hex::encode(&net.take_sent()[0].1);
        assert_eq!(again, accept, "it was lost");
    }

    #[test]
    fn a_lost_packet_is_not_acknowledged_and_order_is_kept() {
        let (mut net, _) = connected();
        let mut say = |sequence, text| {
            let heard = hear(&mut net, &channeled(sequence, text));
            (net.take_sent()[0].1[4], heard)
        };
        assert_eq!(say(0, b"a"), (0b001, vec![b"a".to_vec()]));
        assert_eq!(say(2, b"c"), (0b101, vec![]));
        assert_eq!(say(1, b"b"), (0b111, vec![b"b".to_vec(), b"c".to_vec()]));
    }

    #[test]
    fn messages_after_a_fragmented_one_are_handled() {
        let (mut net, _) = connected();
        let mut heard = Vec::new();
        for (part, chunk) in b"some words".chunks(4).enumerate() {
            let fields = [7, part as u16, 3].map(u16::to_le_bytes).concat();
            let mut packet = channeled(part as u16, &[&fields[..], chunk].concat());
            packet[0] |= packet::FRAGMENTED;
            heard.extend(hear(&mut net, &packet));
        }
        heard.extend(hear(&mut net, &channeled(3, b"next")));
        assert_eq!(heard, [b"some words".to_vec(), b"next".to_vec()]);
    }

    #[test]
    fn unacknowledged_packets_are_repeated_until_a_merged_ack_arrives() {
        let (mut net, c) = connected();
        net.send(ID, CHANNEL, b"x", RELIABLE_ORDERED);
        let first = net.take_sent();
        // Far more often than the five attempts it used to get.
        let mut now = Instant::now();
        for _ in 0..20 {
            now += Duration::from_millis(30);
            assert_eq!(net.update(now, false, &c), 1);
            assert_eq!(net.take_sent(), first);
        }
        let mut merged = vec![packet::MERGED, 21, 0, packet::ACK, 0, 0, LANE, 1];
        merged.resize(3 + 21, 0);
        assert!(hear(&mut net, &merged).is_empty());
        assert_eq!(net.update(now + Duration::from_millis(30), false, &c), 0);
        assert!(net.take_sent().is_empty());
    }

    #[test]
    fn large_messages_are_split_and_sequenced_ones_refused() {
        let (mut net, _) = connected();
        let payload: Vec<u8> = (0..300_000u32).map(|value| value as u8).collect();
        let sequenced = net.send_channeled(ID, CHANNEL, &payload, SEQUENCED);
        assert!(sequenced.is_err());
        net.send(ID, CHANNEL, &payload, RELIABLE_ORDERED);
        let mut receiver = Receiver::new(LANE);
        let (mut fragments, mut got) = (Fragments::default(), Vec::new());
        loop {
            let sent = net.take_sent();
            if sent.is_empty() {
                break;
            }
            assert!(sent.len() <= crate::net::reliable::WINDOW);
            for (_, packet) in sent {
                assert!(packet.len() <= path_mtu::SMALLEST);
                let sequence = u16::from_le_bytes([packet[1], packet[2]]);
                let received = receiver.receive(sequence, &packet);
                for part in received.deliver {
                    got.extend(fragments.accept(&part, Instant::now()));
                }
                let (start, bits) = received.ack.unwrap();
                let [low, high] = start.to_le_bytes();
                let ack = [&[packet::ACK, low, high, packet[3]], &bits[..]].concat();
                hear(&mut net, &ack);
            }
        }
        assert_eq!(got, [payload]);
    }

    #[test]
    fn a_connection_survives_a_new_address() {
        let (mut net, mut c) = connected();
        let elsewhere: SocketAddr = "192.0.2.7:9".parse().unwrap();
        connection(&mut net).connect_time = 77;
        net.expect_sealed(ID, &[7; 32]);
        let say = |net: &mut Transport, packet: &[u8], c: &ServerConfig| -> Vec<Vec<u8>> {
            net.receive(packet, elsewhere, c).unwrap();
            let sent = net.take_sent().into_iter();
            sent.map(|(_, packet)| packet).collect()
        };
        let nothing: Vec<Vec<u8>> = Vec::new();
        let unknown = [vec![packet::PEER_NOT_FOUND]];
        assert_eq!(say(&mut net, &[packet::PING, 1, 0], &c), unknown);
        let refused = [vec![packet::PEER_NOT_FOUND, 1]];
        for wrong in [
            moved(78, 0, 2),
            moved(77, 1, 2),
            moved(77, 0, 3),
            moved(77, 0, 65538),
        ] {
            assert_eq!(say(&mut net, &wrong, &c), refused);
        }
        assert_eq!(say(&mut net, &moved(77, 0, 2), &c), nothing);
        assert_eq!(net.address(ID), client(), "has not used the key yet");
        connection(&mut net).proven = true;
        c.allow_address_change = false;
        assert_eq!(say(&mut net, &moved(77, 0, 2), &c), refused);
        c.allow_address_change = true;
        assert_eq!(say(&mut net, &moved(77, 0, 2), &c), nothing);
        assert_eq!(net.address(ID), elsewhere);
        assert_eq!(net.addresses, [(elsewhere, ID)].into());
    }

    #[test]
    fn a_client_that_forgot_the_connection_is_gone() {
        let (mut net, c) = connected();
        connection(&mut net).remote_id = 5;
        let asked = net.receive(&[packet::PEER_NOT_FOUND], client(), &c);
        assert!(matches!(asked, Ok(Arrival::Nothing)));
        assert_eq!(net.take_sent(), [(client(), moved(0, 0, 5))]);
        let told = net.receive(&[packet::PEER_NOT_FOUND, 1], client(), &c);
        assert!(matches!(told, Ok(Arrival::Left(ID))));
    }

    #[test]
    fn only_whole_size_probes_are_answered() {
        let (mut net, c) = connected();
        for (size, stated, answered) in [
            (1023, 1023u32, false),
            (1164, 1164, true),
            (1164, 1165, false),
            (1432, 1432, true),
            (1433, 1433, false),
        ] {
            let mut probe = vec![0; size];
            probe[0] = packet::MTU_CHECK;
            probe[1..5].copy_from_slice(&stated.to_le_bytes());
            probe[size - 4..].copy_from_slice(&stated.to_le_bytes());
            net.receive(&probe, client(), &c).unwrap();
            let sent = net.take_sent();
            assert_eq!(sent.len(), usize::from(answered), "{size} {stated}");
            let mut sent = sent.iter();
            assert!(sent.all(|(_, p)| p[0] == packet::MTU_OK && p.len() == size));
        }
    }

    #[test]
    fn control_packets_stay_readable_until_the_client_has_sealed_one() {
        let (mut net, _) = connected();
        let key = [7; 32];
        net.expect_sealed(ID, &key);
        let mut cipher = PacketCipher::new(&key);
        let mut opens = |packet: &[u8]| net.unseal(&mut packet.to_vec(), client());

        // The accept was lost, so the client asks again; it has no key yet.
        let connect_request = [packet::CONNECT_REQUEST; 40];
        assert!(opens(&connect_request));
        assert!(opens(&[packet::ACK, 0, 0, 2]));
        for user_data in [
            packet::UNRELIABLE,
            packet::CHANNELED,
            packet::MERGED,
            packet::COMPACT_MERGED,
        ] {
            assert!(!opens(&[user_data; 40]), "property {user_data}");
        }
        let mut sealed = vec![packet::PING, 1, 0];
        cipher.seal(&mut sealed);
        assert!(opens(&sealed));
        assert!(!opens(&sealed), "replayed");
        assert!(!opens(&connect_request));
        let farewell = [packet::DISCONNECT; 9];
        assert!(!opens(&farewell), "only the key holder may disconnect");
        assert!(opens(&[packet::SHUTDOWN_OK]));
    }
}
