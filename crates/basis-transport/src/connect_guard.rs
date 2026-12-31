//! Keeps floods of connection requests cheap: ports of C# `BasisConnectAttemptGate` and of the
//! connect cookies in its LiteNetLib. An address may only start so many connections, and while the
//! server is busy it first has to prove that it receives what is sent to it.

use basis_clock::Instant;
use basis_config::ServerConfig;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub const COOKIE_BYTES: usize = 16;
const MAX_ADDRESSES: usize = 65536;
/// How long a busy moment keeps the check on.
const HOLD: Duration = Duration::from_secs(30);
/// A cookie is good for one to two of these.
const LIFETIME: u64 = 30;

/// The network an address belongs to: an IPv6 /64 counts as one.
pub fn network(ip: IpAddr) -> (bool, u64) {
    match ip.to_canonical() {
        IpAddr::V4(ip) => (false, u64::from(u32::from(ip))),
        IpAddr::V6(ip) => (true, (u128::from(ip) >> 64) as u64),
    }
}

pub struct ConnectGuard {
    secret: [u8; 32],
    started: Instant,
    /// Attempts left, and when that was counted.
    attempts: HashMap<(bool, u64), (f64, Instant)>,
    /// Requests in the current second.
    second: (u64, i32),
    checking_until: Option<Instant>,
}

impl Default for ConnectGuard {
    fn default() -> Self {
        Self {
            secret: rand::random(),
            started: Instant::now(),
            attempts: HashMap::new(),
            second: (0, 0),
            checking_until: None,
        }
    }
}

impl ConnectGuard {
    /// Whether a new connection needs a cookie right now. `busy` means many logins are unfinished.
    pub fn needs_cookie(&mut self, c: &ServerConfig, busy: bool, now: Instant) -> bool {
        match c.connect_cookie_mode {
            ..=0 => return false,
            1 => {}
            2.. => return true,
        }
        let second = now.duration_since(self.started).as_secs();
        if self.second.0 != second {
            self.second = (second, 0);
        }
        self.second.1 += 1;
        let threshold = c.connect_cookie_auto_requests_per_second;
        if threshold > 0 && self.second.1 > threshold || busy {
            self.checking_until = Some(now + HOLD);
        }
        self.checking_until.is_some_and(|until| now < until)
    }

    pub fn cookie(&self, addr: SocketAddr, connect_time: i64, now: Instant) -> [u8; COOKIE_BYTES] {
        self.cookie_of(addr, connect_time, self.window(now))
    }

    pub fn is_valid(&self, cookie: &[u8], addr: SocketAddr, time: i64, now: Instant) -> bool {
        let window = self.window(now);
        let windows = [Some(window), window.checked_sub(1)];
        let mut windows = windows.into_iter().flatten();
        windows.any(|window| {
            // Compared in constant time.
            let expected = self.cookie_of(addr, time, window);
            let pairs = expected.iter().zip(cookie);
            cookie.len() == expected.len() && pairs.fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
        })
    }

    fn window(&self, now: Instant) -> u64 {
        now.duration_since(self.started).as_secs() / LIFETIME
    }

    fn cookie_of(&self, addr: SocketAddr, connect_time: i64, window: u64) -> [u8; COOKIE_BYTES] {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("any length of key will do");
        mac.update(addr.to_string().as_bytes());
        mac.update(&connect_time.to_le_bytes());
        mac.update(&window.to_le_bytes());
        let mut cookie = [0; COOKIE_BYTES];
        cookie.copy_from_slice(&mac.finalize().into_bytes()[..COOKIE_BYTES]);
        cookie
    }

    /// Counts an attempt; `false` if this address has made too many. This machine is exempt.
    pub fn admit(&mut self, ip: IpAddr, c: &ServerConfig, now: Instant) -> bool {
        let rate = f64::from(c.connect_attempts_per_second);
        if rate <= 0.0 || ip.to_canonical().is_loopback() {
            return true;
        }
        let burst = f64::from(c.connect_attempt_burst.max(1));
        let refilled = |(tokens, at): (f64, Instant)| {
            (tokens + now.duration_since(at).as_secs_f64() * rate).min(burst)
        };
        let key = network(ip);
        if self.attempts.len() >= MAX_ADDRESSES && !self.attempts.contains_key(&key) {
            self.attempts.retain(|_, bucket| refilled(*bucket) < burst);
            if self.attempts.len() >= MAX_ADDRESSES {
                self.attempts.clear();
            }
        }
        let tokens = self.attempts.get(&key).map_or(burst, |b| refilled(*b));
        let admitted = tokens >= 1.0;
        let left = if admitted { tokens - 1.0 } else { tokens };
        self.attempts.insert(key, (left, now));
        admitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_may_start_a_burst_and_then_a_few_per_second() {
        let (mut guard, c, now) = (
            ConnectGuard::default(),
            ServerConfig::default(),
            Instant::now(),
        );
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let mut admitted = |text: &str, tries: usize, at| {
            let tries = (0..tries).filter(|_| guard.admit(ip(text), &c, at));
            tries.count()
        };
        assert_eq!(admitted("10.0.0.1", 30, now), 20);
        assert_eq!(admitted("::ffff:10.0.0.1", 5, now), 0, "the same");
        assert_eq!(admitted("10.0.0.2", 5, now), 5);
        assert_eq!(admitted("2001:db8::1", 20, now), 20);
        assert_eq!(admitted("2001:db8::ffff:2", 1, now), 0, "one network");
        assert_eq!(admitted("127.0.0.1", 100, now), 100);
        assert_eq!(admitted("10.0.0.1", 9, now + Duration::from_secs(2)), 8);
    }

    #[test]
    fn cookies_are_asked_for_when_busy() {
        let now = Instant::now();
        let mut guard = ConnectGuard::default();
        let mut c = ServerConfig::default();
        for _ in 0..100 {
            assert!(!guard.needs_cookie(&c, false, now));
        }
        assert!(guard.needs_cookie(&c, false, now));
        let later = |seconds| now + Duration::from_secs(seconds);
        assert!(guard.needs_cookie(&c, false, later(29)));
        assert!(!guard.needs_cookie(&c, false, later(31)));
        assert!(guard.needs_cookie(&c, true, later(32)));
        c.connect_cookie_mode = 0;
        assert!(!guard.needs_cookie(&c, true, later(32)));
        c.connect_cookie_mode = 2;
        assert!(guard.needs_cookie(&c, false, later(90)));
    }

    #[test]
    fn a_cookie_belongs_to_one_request_for_a_while() {
        let guard = ConnectGuard::default();
        let now = Instant::now();
        let addr: SocketAddr = "10.0.0.1:5".parse().unwrap();
        let cookie = guard.cookie(addr, 7, now);
        let later = |seconds| now + Duration::from_secs(seconds);
        assert!(guard.is_valid(&cookie, addr, 7, later(29)));
        assert!(!guard.is_valid(&cookie, addr, 7, later(61)));
        assert!(!guard.is_valid(&cookie, addr, 8, now));
        assert!(!guard.is_valid(&cookie, "10.0.0.1:6".parse().unwrap(), 7, now));
        assert!(!guard.is_valid(&cookie[..15], addr, 7, now));
        assert!(!ConnectGuard::default().is_valid(&cookie, addr, 7, now));
    }
}
