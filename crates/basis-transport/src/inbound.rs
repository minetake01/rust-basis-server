//! Reading the socket on a thread of its own.
//!
//! A read timeout on the socket would be simpler, but Windows throws away the datagram that
//! arrives while a receive is timing out.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Datagrams read ahead of the server. Beyond that the system's own buffer fills up.
const READ_AHEAD: usize = 4096;
const MAX_DATAGRAM: usize = 65536;

type Datagram = (Vec<u8>, SocketAddr);

pub struct Inbound {
    datagrams: Option<Receiver<io::Result<Datagram>>>,
    socket: UdpSocket,
    stopping: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Inbound {
    pub fn start(socket: UdpSocket) -> io::Result<Self> {
        let (sender, datagrams) = sync_channel(READ_AHEAD);
        let stopping = Arc::new(AtomicBool::new(false));
        let (source, stop) = (socket.try_clone()?, Arc::clone(&stopping));
        let reader = std::thread::Builder::new()
            .name("udp-receive".into())
            .spawn(move || {
                let mut buffer = vec![0; MAX_DATAGRAM];
                loop {
                    let received = source.recv_from(&mut buffer);
                    if stop.load(Ordering::Acquire) {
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
            })?;
        Ok(Self {
            datagrams: Some(datagrams),
            socket,
            stopping,
            reader: Some(reader),
        })
    }

    /// The next datagram, or `None` if none arrives in time.
    pub fn next(&self, timeout: Duration) -> io::Result<Option<Datagram>> {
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
        let woken = self.socket.local_addr().and_then(|mut address| {
            if address.ip().is_unspecified() {
                address.set_ip(match address {
                    SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                    SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
                });
            }
            self.socket.send_to(&[], address)
        });
        if let (Ok(_), Some(reader)) = (woken, self.reader.take()) {
            let _ = reader.join();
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
        let inbound = Inbound::start(socket).unwrap();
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
        drop(Inbound::start(socket).unwrap());
        UdpSocket::bind(("0.0.0.0", port)).unwrap();
    }
}
