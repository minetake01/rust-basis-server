//! Finding out how large packets to a client may be: LiteNetLib's `NetPeer.UpdateMtuLogic`.

use basis_clock::Instant;
use basis_config::ServerConfig;
use std::net::UdpSocket;
use std::time::Duration;

/// Sizes that are tried, smallest first. The first one gets through everywhere.
const SIZES: [usize; 6] = [1024, 1164, 1392, 1404, 1424, 1432];
pub const LARGEST: usize = SIZES[SIZES.len() - 1];
pub const SMALLEST: usize = SIZES[0];
const PROBE_INTERVAL: Duration = Duration::from_millis(1000);
const MAX_ATTEMPTS: u32 = 4;

/// What is known about the way to one client.
pub struct PathMtu {
    index: usize,
    size: usize,
    attempts: u32,
    finished: bool,
    last_probe: Instant,
}

impl PathMtu {
    pub fn new(c: &ServerConfig, now: Instant) -> Self {
        let mut path = Self {
            index: 0,
            size: SIZES[0],
            attempts: 0,
            finished: false,
            last_probe: now,
        };
        path.reset(c);
        path
    }

    /// Starts over, for a client that may be somewhere else now.
    pub fn reset(&mut self, c: &ServerConfig) {
        self.index = 0;
        self.size = SIZES[0];
        self.finished = !c.mtu_discovery;
        if let Ok(size @ 1..) = usize::try_from(c.mtu_override) {
            // Less than this has no room for the headers.
            self.size = size.max(64);
            self.finished = true;
        }
    }

    /// Largest packet that gets through, as far as is known.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The size to try now. `sealing` is what the client's encryption adds to its answer, which has
    /// to get through as well.
    pub fn probe(&mut self, now: Instant, sealing: usize) -> Option<usize> {
        if self.finished || now.duration_since(self.last_probe) < PROBE_INTERVAL {
            return None;
        }
        self.last_probe = now;
        self.attempts += 1;
        if self.attempts >= MAX_ATTEMPTS {
            self.finished = true;
            return None;
        }
        Some(SIZES.get(self.index + 1)? - sealing)
    }

    /// The system would not even send the probe.
    pub fn give_up(&mut self) {
        self.finished = true;
    }

    /// The client is trying too, so there is reason to go on.
    pub fn heard_probe(&mut self) {
        self.attempts = 0;
    }

    /// A probe came back.
    pub fn confirm(&mut self, size: usize, sealing: usize) {
        let next = SIZES.get(self.index + 1).copied();
        if let Some(next) = next.filter(|next| !self.finished && size + sealing == *next) {
            self.index += 1;
            self.size = next;
            self.finished = self.index + 1 == SIZES.len();
        }
    }
}

/// Has the system refuse or drop packets that are too large, instead of cutting them up. Without
/// it every probe would succeed. Like C#, not on macOS, and only for IPv4.
#[cfg(any(windows, target_os = "linux", target_os = "android"))]
pub fn forbid_fragments(socket: &UdpSocket) -> std::io::Result<()> {
    #[cfg(windows)]
    let result = {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_DONTFRAGMENT};
        let on = 1i32.to_ne_bytes();
        // SAFETY: the socket is open while borrowed, and `on` is as long as stated.
        unsafe {
            setsockopt(
                socket.as_raw_socket() as usize,
                IPPROTO_IP,
                IP_DONTFRAGMENT,
                on.as_ptr(),
                on.len() as i32,
            )
        }
    };
    #[cfg(not(windows))]
    let result = {
        use std::os::fd::AsRawFd;
        let always = libc::IP_PMTUDISC_DO;
        // SAFETY: the socket is open while borrowed, and `always` is as long as stated.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MTU_DISCOVER,
                std::ptr::from_ref(&always).cast(),
                std::mem::size_of_val(&always) as libc::socklen_t,
            )
        }
    };
    match result {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
pub fn forbid_fragments(_: &UdpSocket) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_grows_as_long_as_probes_come_back() {
        let mut now = Instant::now();
        let mut path = PathMtu::new(&ServerConfig::default(), now);
        assert_eq!(path.probe(now, 0), None, "not at once");
        for size in &SIZES[1..] {
            now += PROBE_INTERVAL;
            assert_eq!(path.probe(now, 24), Some(size - 24));
            path.confirm(size - 25, 24);
            assert!(path.size() < *size, "not what was asked");
            path.confirm(size - 24, 24);
            assert_eq!(path.size(), *size);
            path.heard_probe();
        }
        assert_eq!(path.probe(now + PROBE_INTERVAL, 24), None);
        path.reset(&ServerConfig::default());
        assert_eq!(path.size(), SMALLEST);
    }

    #[test]
    fn it_stops_after_three_probes_without_an_answer() {
        let mut now = Instant::now();
        let mut path = PathMtu::new(&ServerConfig::default(), now);
        let mut probes = 0;
        for _ in 0..10 {
            now += PROBE_INTERVAL;
            probes += path.probe(now, 0).iter().count();
        }
        assert_eq!((probes, path.size()), (3, SMALLEST));
        path.confirm(SIZES[1], 0);
        assert_eq!(path.size(), SMALLEST, "too late");
    }

    #[test]
    fn settings_can_pin_the_size() {
        let now = Instant::now();
        for (mtu_discovery, mtu_override, size) in [(false, 0, 1024), (true, 1300, 1300)] {
            let c = ServerConfig {
                mtu_discovery,
                mtu_override,
                ..Default::default()
            };
            let mut path = PathMtu::new(&c, now);
            assert_eq!(path.size(), size);
            assert_eq!(path.probe(now + PROBE_INTERVAL, 0), None);
        }
    }

    #[test]
    fn the_system_accepts_the_option() {
        forbid_fragments(&UdpSocket::bind("127.0.0.1:0").unwrap()).unwrap();
    }
}
