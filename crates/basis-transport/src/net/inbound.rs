//! Reading the socket on a thread of its own.
//!
//! A read timeout on the socket would be simpler, but Windows throws away the datagram that
//! arrives while a receive is timing out.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(feature = "virtual-time"))]
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Datagrams read ahead of the server. Beyond that the system's own buffer fills up.
const READ_AHEAD: usize = 4096;
const MAX_DATAGRAM: usize = 65536;

type Datagram = (Vec<u8>, SocketAddr);

pub struct Inbound {
    datagrams: Option<Receiver<io::Result<Datagram>>>,
    stopping: Arc<AtomicBool>,
    readers: Vec<(UdpSocket, JoinHandle<()>)>,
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
        let (sender, datagrams) = sync_channel(READ_AHEAD);
        let mut inbound = Self {
            datagrams: Some(datagrams),
            stopping: Arc::new(AtomicBool::new(false)),
            readers: Vec::new(),
            #[cfg(feature = "virtual-time")]
            step: None,
            #[cfg(feature = "virtual-time")]
            steps: 0,
        };
        for socket in sockets {
            let (source, sender) = (socket.try_clone()?, sender.clone());
            let stopping = Arc::clone(&inbound.stopping);
            let reader = std::thread::Builder::new()
                .name("udp-receive".into())
                .spawn(move || read(&source, &sender, &stopping))?;
            inbound.readers.push((socket, reader));
        }
        Ok(inbound)
    }

    /// The next datagram, or `None` if none arrives in time.
    #[cfg(not(feature = "virtual-time"))]
    pub fn next(&mut self, timeout: Duration) -> io::Result<Option<Datagram>> {
        let Some(datagrams) = &self.datagrams else {
            return Ok(None);
        };
        match datagrams.recv_timeout(timeout) {
            Ok(received) => received.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("the receiving thread stopped"))
            }
        }
    }
}

/// Virtual time. Whoever drives the server sends `[STEP][number:4][milliseconds:4]` to its port and
/// gets the same back once that much time has passed. What was sent before is dealt with first. The
/// request may get lost like any other packet, so it can be repeated: numbers only go up.
#[cfg(feature = "virtual-time")]
mod steps {
    use super::*;
    use basis_clock::Instant;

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
            let stopped = || io::Error::other("the receiving thread stopped");
            let datagrams = self.datagrams.as_ref().ok_or_else(stopped)?;
            loop {
                let received = match &self.step {
                    None => Some(datagrams.recv().map_err(|_| stopped())?),
                    Some(_) => datagrams.try_recv().ok(),
                };
                if let Some(received) = received {
                    let datagram = received?;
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
            let reader = &self.readers[usize::from(from.is_ipv6())];
            reader.0.send_to(request, from).map(|_| ())
        }
    }
}

fn read(socket: &UdpSocket, sender: &SyncSender<io::Result<Datagram>>, stopping: &AtomicBool) {
    let mut buffer = vec![0; MAX_DATAGRAM];
    loop {
        let received = socket.recv_from(&mut buffer);
        if stopping.load(Ordering::Acquire) {
            return;
        }
        let received = match received {
            Ok((length, from)) => Ok((buffer[..length].to_vec(), from)),
            // An address that closed answers with an ICMP error. That peer times out.
            Err(e) if is_harmless(&e) => continue,
            Err(e) => Err(e),
        };
        let failed = received.is_err();
        if sender.send(received).is_err() || failed {
            return;
        }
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
        self.datagrams = None;
        for (socket, reader) in self.readers.drain(..) {
            let woken = socket.local_addr().and_then(|mut address| {
                if address.ip().is_unspecified() {
                    address.set_ip(match address {
                        SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                        SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
                    });
                }
                socket.send_to(&[], address)
            });
            if woken.is_ok() {
                let _ = reader.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
