//! Answers to those who only want to know about the server: C# `BasisServerInfoQuery`.

use super::*;
use crate::net::packet;

/// Answers per second, and in a row.
const RATE: f64 = 100.0;
const BURST: f64 = 200.0;
const INTERVAL_PER_ADDRESS: Duration = Duration::from_millis(500);
const MAX_ADDRESSES: usize = 4096;

pub(super) struct InfoQueries {
    last_seen: HashMap<IpAddr, Instant>,
    answers: Bucket,
}

impl Default for InfoQueries {
    fn default() -> Self {
        Self {
            last_seen: HashMap::new(),
            answers: Bucket::new(BURST, Instant::now()),
        }
    }
}

impl InfoQueries {
    fn admit(&mut self, ip: IpAddr, now: Instant) -> bool {
        let last = self.last_seen.get(&ip);
        if last.is_some_and(|last| now.duration_since(*last) < INTERVAL_PER_ADDRESS) {
            return false;
        }
        if self.last_seen.len() > MAX_ADDRESSES {
            self.last_seen.clear();
        }
        self.last_seen.insert(ip, now);
        let answers = &mut self.answers;
        answers
            .refill(BURST, now, |seconds| seconds * RATE)
            .take(1.0)
    }
}

impl Server {
    /// Whether a datagram is such a question, which may come in a packet for those not connected.
    pub(super) fn answer_info_query(&mut self, data: &[u8], from: SocketAddr) -> bool {
        let wrapped = data.len() >= 2 && packet::kind(data) == Some(packet::UNCONNECTED);
        let query = if wrapped { &data[1..] } else { data };
        if query.len() < 8 || query[..4] != SERVER_INFO_QUERY_MAGIC.to_le_bytes() {
            return false;
        }
        let long_enough = query.len() >= SERVER_INFO_MIN_REQUEST_BYTES;
        if !long_enough || !self.info_queries.admit(from.ip(), Instant::now()) {
            return true;
        }
        let small = |count: usize| count.min(usize::from(u16::MAX)) as u16;
        let mut w = Writer::with_capacity(385);
        if wrapped {
            w.put_u8(packet::UNCONNECTED);
        }
        w.put_u32(SERVER_INFO_RESPONSE_MAGIC);
        w.put_u16(SERVER_INFO_PROTOCOL_VERSION);
        // The number of the question.
        w.put_bytes(&query[6..8]);
        w.put_u16(small(self.players().len()));
        w.put_u16(small(self.config.peer_limit));
        for (text, most) in [
            (&self.config.server_name, SERVER_INFO_NAME_MAX),
            (&self.config.server_motd, SERVER_INFO_MOTD_MAX),
        ] {
            w.put_string(&dotnet::truncate(text, most));
        }
        self.net.send_raw(w.as_slice(), from);
        true
    }
}
