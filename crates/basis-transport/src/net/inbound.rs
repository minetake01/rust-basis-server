//! Reading the socket on a thread of its own.
//!
//! A read timeout on the socket would be simpler, but Windows throws away the datagram that
//! arrives while a receive is timing out.

use basis_clock::Instant;
use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// Datagrams read ahead of the server. Beyond that the system's own buffer fills up.
const READ_AHEAD: usize = 16384;
const MAX_DATAGRAM: usize = 65536;
/// When datagrams come faster than this, the next ones are left to gather for as long. To wake two
/// threads for each would take far longer than to handle it.
const GATHERING: Duration = Duration::from_micros(700);
/// How often a reader looks whether the server has stopped.
#[cfg(any(target_os = "linux", target_os = "android"))]
const LOOK_UP: Duration = Duration::from_millis(250);

type Datagram = (Vec<u8>, SocketAddr);

/// What the readers have for the server. It takes all there is at once, and is only woken if it
/// waits: with many players, to hand over datagrams one by one takes longer than to read them.
#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    arrived: Condvar,
    room: Condvar,
}

#[derive(Default)]
struct State {
    datagrams: Vec<Datagram>,
    /// When the first of them was read.
    since: Option<Instant>,
    failed: Option<io::Error>,
    /// The server waits for `arrived`.
    waits: bool,
    closed: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `false` if nobody wants any more.
    fn push(&self, more: &mut Vec<Datagram>, failed: Option<io::Error>) -> bool {
        let state = self.lock();
        let full = |state: &mut State| state.datagrams.len() >= READ_AHEAD && !state.closed;
        let state = self.room.wait_while(state, full);
        let mut state = state.unwrap_or_else(|e| e.into_inner());
        state.since.get_or_insert_with(Instant::now);
        state.datagrams.append(more);
        let goes_on = failed.is_none() && !state.closed;
        state.failed = state.failed.take().or(failed);
        if state.waits {
            self.arrived.notify_one();
        }
        goes_on
    }

    /// All there is, as soon as there is something, and since when. Without a `timeout` it waits as
    /// long as it takes.
    fn take(&self, timeout: Option<Duration>) -> io::Result<(Option<Instant>, Vec<Datagram>)> {
        let mut state = self.lock();
        let nothing = |state: &mut State| state.datagrams.is_empty() && state.failed.is_none();
        if nothing(&mut state) && timeout != Some(Duration::ZERO) {
            state.waits = true;
            state = match timeout {
                Some(timeout) => {
                    let waited = self.arrived.wait_timeout_while(state, timeout, nothing);
                    waited.unwrap_or_else(|e| e.into_inner()).0
                }
                None => {
                    let waited = self.arrived.wait_while(state, nothing);
                    waited.unwrap_or_else(|e| e.into_inner())
                }
            };
            state.waits = false;
        }
        if state.datagrams.is_empty() {
            return state.failed.take().map_or(Ok((None, Vec::new())), Err);
        }
        if state.datagrams.len() >= READ_AHEAD {
            self.room.notify_all();
        }
        Ok((state.since.take(), std::mem::take(&mut state.datagrams)))
    }
}

pub struct Inbound {
    queue: Arc<Queue>,
    /// Taken from the queue, and next to be handled.
    taken: VecDeque<Datagram>,
    /// When the first of those was read.
    pub since: Option<Instant>,
    stopping: Arc<AtomicBool>,
    sockets: Vec<UdpSocket>,
    readers: Vec<JoinHandle<()>>,
    #[cfg(feature = "virtual-time")]
    step: Option<steps::Step>,
    /// The number of the last one that is over.
    #[cfg(feature = "virtual-time")]
    steps: u32,
}

/// Windows wakes threads that wait for a time only every 15 ms, unless it is asked to do better.
#[cfg(windows)]
fn wake_on_time() {
    // SAFETY: it takes a number and nothing else. It ends with the process.
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn wake_on_time() {}

impl Inbound {
    pub fn start(sockets: Vec<UdpSocket>) -> io::Result<Self> {
        wake_on_time();
        let mut inbound = Self {
            queue: Arc::default(),
            taken: VecDeque::new(),
            since: None,
            stopping: Arc::new(AtomicBool::new(false)),
            sockets: Vec::new(),
            readers: Vec::new(),
            #[cfg(feature = "virtual-time")]
            step: None,
            #[cfg(feature = "virtual-time")]
            steps: 0,
        };
        // Where one thread can wait for several sockets, it does: to wake more of them costs more.
        let together = if Source::TAKES_MANY { sockets.len() } else { 1 };
        for sockets in sockets.chunks(together.max(1)) {
            let sockets = sockets.iter().map(UdpSocket::try_clone);
            let sockets: Vec<UdpSocket> = sockets.collect::<io::Result<_>>()?;
            let queue = Arc::clone(&inbound.queue);
            let stopping = Arc::clone(&inbound.stopping);
            let reader = std::thread::Builder::new()
                .name("udp-receive".into())
                .spawn(move || read(&sockets, &queue, &stopping))?;
            inbound.readers.push(reader);
        }
        inbound.sockets = sockets;
        Ok(inbound)
    }

    /// The next datagram, or `None` if none arrives in time.
    #[cfg(not(feature = "virtual-time"))]
    pub fn next(&mut self, timeout: Duration) -> io::Result<Option<Datagram>> {
        self.pull(Some(timeout))
    }

    /// Whether datagrams have arrived that are not handled yet.
    pub fn is_behind(&self) -> bool {
        !self.taken.is_empty()
    }

    fn pull(&mut self, timeout: Option<Duration>) -> io::Result<Option<Datagram>> {
        if self.taken.is_empty() {
            let (since, taken) = self.queue.take(timeout)?;
            (self.since, self.taken) = (since, taken.into());
        }
        Ok(self.taken.pop_front())
    }
}

/// Virtual time. Whoever drives the server sends `[STEP][number:4][milliseconds:4]` to its port and
/// gets the same back once that much time has passed. What was sent before is dealt with first. The
/// request may get lost like any other packet, so it can be repeated: numbers only go up.
#[cfg(feature = "virtual-time")]
mod steps {
    use super::{io, Datagram, Duration, Inbound, Instant};

    /// No packet of the transport begins like this.
    const STEP: &[u8] = b"\xFFparity step";

    pub(super) struct Step {
        number: u32,
        until: Instant,
        request: Datagram,
    }

    impl Step {
        fn read(request: &Datagram) -> Option<Self> {
            let (number, time) = request.0.strip_prefix(STEP)?.split_first_chunk()?;
            let time = u32::from_le_bytes(time.try_into().ok()?);
            Some(Self {
                number: u32::from_le_bytes(*number),
                until: Instant::now() + Duration::from_millis(time.into()),
                request: request.clone(),
            })
        }
    }

    impl Inbound {
        /// Like the real one, except that waiting takes no time.
        pub fn next(&mut self, timeout: Duration) -> io::Result<Option<Datagram>> {
            loop {
                let wait = self.step.as_ref().map(|_| Duration::ZERO);
                if let Some(datagram) = self.pull(wait)? {
                    let Some(step) = Step::read(&datagram) else {
                        return Ok(Some(datagram));
                    };
                    if step.number <= self.steps {
                        self.answer(&step.request)?;
                    } else if self.step.is_none() {
                        self.step = Some(step);
                    }
                    continue;
                }
                let left = self.step.as_ref().map(|step| step.until - Instant::now());
                if let Some(left) = left.filter(|left| !left.is_zero()) {
                    basis_clock::wait_for_others();
                    basis_clock::advance(timeout.min(left));
                    return Ok(None);
                }
                if let Some(step) = self.step.take() {
                    self.steps = step.number;
                    self.answer(&step.request)?;
                }
            }
        }

        fn answer(&self, (request, from): &Datagram) -> io::Result<()> {
            let socket = &self.sockets[usize::from(from.is_ipv6())];
            socket.send_to(request, from).map(|_| ())
        }
    }
}

fn read(sockets: &[UdpSocket], queue: &Queue, stopping: &AtomicBool) {
    let mut source = Source::new();
    let mut datagrams = Vec::new();
    loop {
        let asked = Instant::now();
        let received = source.receive(sockets, &mut datagrams);
        if stopping.load(Ordering::Acquire) {
            return;
        }
        let more_waits = datagrams.len() >= Source::MOST;
        // An address that closed answers with an ICMP error. That peer times out.
        let failed = received.err().filter(|e| !is_harmless(e));
        if (failed.is_some() || !datagrams.is_empty()) && !queue.push(&mut datagrams, failed) {
            return;
        }
        if Source::TAKES_MANY && !more_waits && asked.elapsed() < GATHERING {
            std::thread::sleep(GATHERING);
        }
    }
}

/// Reads one datagram at a time.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
struct Source(Vec<u8>);

#[cfg(not(any(target_os = "linux", target_os = "android")))]
impl Source {
    const TAKES_MANY: bool = false;
    const MOST: usize = 1;

    fn new() -> Self {
        Self(vec![0; MAX_DATAGRAM])
    }

    /// Waits for a datagram at the one socket there is.
    fn receive(&mut self, sockets: &[UdpSocket], out: &mut Vec<Datagram>) -> io::Result<()> {
        let (length, from) = sockets[0].recv_from(&mut self.0)?;
        out.push((self.0[..length].to_vec(), from));
        Ok(())
    }
}

/// Reads all datagrams there are with one call.
#[cfg(any(target_os = "linux", target_os = "android"))]
struct Source(Vec<u8>);

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Source {
    /// With virtual time, nothing may depend on how long something really takes.
    const TAKES_MANY: bool = !cfg!(feature = "virtual-time");
    /// Most datagrams in one call.
    const MOST: usize = 64;

    fn new() -> Self {
        // The system only gives memory to what is written to, which is little of it.
        Self(vec![0; MAX_DATAGRAM * Self::MOST])
    }

    /// Waits for a datagram at any of the sockets, and takes those that are there as well.
    fn receive(&mut self, sockets: &[UdpSocket], out: &mut Vec<Datagram>) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let waits = sockets.iter().map(|socket| libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut waits: Vec<libc::pollfd> = waits.collect();
        // SAFETY: the list is as long as stated, and the sockets are open while borrowed.
        let ready = unsafe {
            let count = waits.len() as libc::nfds_t;
            libc::poll(
                waits.as_mut_ptr(),
                count,
                LOOK_UP.as_millis() as libc::c_int,
            )
        };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        let ready = sockets.iter().zip(&waits);
        let mut result = Ok(());
        for (socket, _) in ready.filter(|(_, wait)| wait.revents != 0) {
            // One that fails must not keep the others from being read.
            result = result.and(self.take(socket, out));
        }
        result
    }

    /// Takes the datagrams there are.
    fn take(&mut self, socket: &UdpSocket, out: &mut Vec<Datagram>) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: zeroes are valid for these, as they are numbers and pointers.
        let mut from: [libc::sockaddr_storage; Self::MOST] = unsafe { std::mem::zeroed() };
        let mut parts: [libc::iovec; Self::MOST] = unsafe { std::mem::zeroed() };
        let mut headers: [libc::mmsghdr; Self::MOST] = unsafe { std::mem::zeroed() };
        let (buffers, _) = self.0.as_chunks_mut::<MAX_DATAGRAM>();
        for (index, buffer) in buffers.iter_mut().enumerate() {
            parts[index].iov_base = buffer.as_mut_ptr().cast();
            parts[index].iov_len = buffer.len();
            let header = &mut headers[index].msg_hdr;
            header.msg_name = std::ptr::from_mut(&mut from[index]).cast();
            header.msg_namelen = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            header.msg_iov = &mut parts[index];
            header.msg_iovlen = 1;
        }
        // SAFETY: each header names a buffer and an address of its own, as long as stated, which
        // outlive the call.
        let count = unsafe {
            libc::recvmmsg(
                socket.as_raw_fd(),
                headers.as_mut_ptr(),
                Self::MOST as libc::c_uint,
                libc::MSG_DONTWAIT as _,
                std::ptr::null_mut(),
            )
        };
        let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
        for (index, header) in headers[..count].iter().enumerate() {
            let data = &self.0[index * MAX_DATAGRAM..][..header.msg_len as usize];
            // SAFETY: the system has written an address of this length.
            let from = unsafe { socket2::SockAddr::new(from[index], header.msg_hdr.msg_namelen) };
            out.extend(from.as_socket().map(|from| (data.to_vec(), from)));
        }
        Ok(())
    }
}

fn is_harmless(error: &io::Error) -> bool {
    use io::ErrorKind::{ConnectionRefused, ConnectionReset, Interrupted, TimedOut, WouldBlock};
    matches!(
        error.kind(),
        ConnectionReset | ConnectionRefused | Interrupted | TimedOut | WouldBlock
    ) || error.raw_os_error() == Some(10040) // larger than any datagram we accept
}

impl Drop for Inbound {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Frees a reader waiting for room, then one waiting for a datagram.
        self.queue.lock().closed = true;
        self.queue.room.notify_all();
        let mut woken = true;
        for socket in &self.sockets {
            let sent = socket.local_addr().and_then(|mut address| {
                if address.ip().is_unspecified() {
                    address.set_ip(match address {
                        SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                        SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
                    });
                }
                socket.send_to(&[], address)
            });
            woken &= sent.is_ok();
        }
        // With a time limit they end by themselves.
        if woken || Source::TAKES_MANY {
            for reader in self.readers.drain(..) {
                let _ = reader.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_lost_when_a_datagram_arrives_as_the_wait_ends() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let mut inbound = Inbound::start(vec![socket]).unwrap();
        let sending = std::thread::spawn(move || {
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            for number in 0..2000u32 {
                client.send_to(&number.to_le_bytes(), address).unwrap();
                let (since, pause) = (Instant::now(), 900 + u64::from(number * 37 % 300));
                while since.elapsed() < Duration::from_micros(pause) {
                    std::thread::yield_now();
                }
            }
        });
        let (mut received, mut quiet) = (Vec::new(), 0);
        while received.len() < 2000 && quiet < 5000 {
            match inbound.next(Duration::from_millis(1)).unwrap() {
                Some((datagram, _)) => {
                    received.push(u32::from_le_bytes(datagram.try_into().unwrap()));
                }
                None => quiet += 1,
            }
        }
        sending.join().unwrap();
        assert_eq!(received, (0..2000).collect::<Vec<_>>());
    }

    #[test]
    fn dropping_it_frees_the_port() {
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(Inbound::start(vec![socket]).unwrap());
        UdpSocket::bind(("0.0.0.0", port)).unwrap();
    }
}
