//! Per-channel delivery state, a port of LiteNetLib's `ReliableChannel` and `SequencedChannel`
//! plus the fragment reassembly of `NetPeer`. Packets are complete datagrams with the 4-byte
//! channeled header `[property][sequence:2][channel id]`.

use basis_clock::Instant;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

pub const MAX_SEQUENCE: u16 = 32768;
/// Packets a sender may have in flight on one reliable channel.
pub const WINDOW: usize = 128;
const HEADER: usize = 4;
const FRAGMENT_HEADER: usize = 6;
const FRAGMENTED: u8 = 0x80;
/// `(WINDOW - 1) / 8 + 2`: LiteNetLib sends one byte more than the window needs.
const ACK_BYTES: usize = 17;

/// LiteNetLib `DeliveryMethod`.
pub mod delivery {
    pub const RELIABLE_UNORDERED: u8 = 0;
    pub const SEQUENCED: u8 = 1;
    pub const RELIABLE_ORDERED: u8 = 2;
    pub const RELIABLE_SEQUENCED: u8 = 3;
    pub const UNRELIABLE: u8 = 4;
}
use delivery::{RELIABLE_ORDERED as ORDERED, RELIABLE_UNORDERED as UNORDERED, SEQUENCED};

/// The number packets carry for a channel and one of the reliable methods or `SEQUENCED`.
pub fn lane(channel: u8, delivery: u8) -> u8 {
    channel * 4 + delivery
}

/// The channel and the method of a [`lane`].
pub fn split_lane(lane: u8) -> (u8, u8) {
    (lane / 4, lane % 4)
}

const MAX_FRAGMENT_SETS: usize = 64 * 64 * 2;
const FRAGMENT_STALE: Duration = Duration::from_secs(30);

/// Signed distance from `expected` to `number` on the sequence ring.
fn relative(number: u16, expected: u16) -> i32 {
    let (max, half) = (i32::from(MAX_SEQUENCE), i32::from(MAX_SEQUENCE / 2));
    (i32::from(number) - i32::from(expected) + max + half) % max - half
}

fn advance(sequence: u16, by: usize) -> u16 {
    ((usize::from(sequence) + by) % usize::from(MAX_SEQUENCE)) as u16
}

fn bit(sequence: u16) -> (usize, u8) {
    let index = usize::from(sequence) % WINDOW;
    (index / 8, 1 << (index % 8))
}

/// What to do with an incoming packet.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Received {
    /// Sequence and bitset of the acknowledgement to send, if the packet is to be answered.
    pub ack: Option<(u16, Vec<u8>)>,
    /// Packets that are now deliverable, in order.
    pub deliver: Vec<Vec<u8>>,
}

pub struct Receiver {
    delivery: u8,
    /// Next sequence to deliver; for the sequenced methods, the newest one seen.
    next: u16,
    window_start: u16,
    acks: [u8; ACK_BYTES],
    /// Packets that arrived ahead of a gap. Unordered ones were already delivered and are empty.
    early: HashMap<u16, Vec<u8>>,
}

impl Receiver {
    pub fn new(channel_id: u8) -> Self {
        Self {
            delivery: split_lane(channel_id).1,
            next: 0,
            window_start: 0,
            acks: [0; ACK_BYTES],
            early: HashMap::new(),
        }
    }

    pub fn receive(&mut self, sequence: u16, packet: &[u8]) -> Received {
        if sequence >= MAX_SEQUENCE {
            return Received::default();
        }
        match self.delivery {
            UNORDERED | ORDERED => self.receive_reliable(sequence, packet),
            _ => self.receive_sequenced(sequence, packet),
        }
    }

    fn receive_sequenced(&mut self, sequence: u16, packet: &[u8]) -> Received {
        let mut out = Received::default();
        if packet[0] & FRAGMENTED != 0 {
            return out;
        }
        if relative(sequence, self.next) > 0 {
            self.next = sequence;
            out.deliver.push(packet.to_vec());
        }
        if self.delivery != SEQUENCED {
            out.ack = Some((self.next, Vec::new()));
        }
        out
    }

    fn receive_reliable(&mut self, sequence: u16, packet: &[u8]) -> Received {
        let mut out = Received::default();
        let ahead = relative(sequence, self.window_start);
        if ahead < 0 || relative(sequence, self.next) >= WINDOW as i32 {
            return out;
        }
        for _ in WINDOW as i32..=ahead {
            let (byte, mask) = bit(self.window_start);
            self.acks[byte] &= !mask;
            self.window_start = advance(self.window_start, 1);
        }
        let (byte, mask) = bit(sequence);
        let duplicate = self.acks[byte] & mask != 0;
        self.acks[byte] |= mask;
        out.ack = Some((self.window_start, self.acks.to_vec()));
        if duplicate {
            return out;
        }
        let ordered = self.delivery == ORDERED;
        if sequence != self.next {
            if ordered {
                self.early.insert(sequence, packet.to_vec());
            } else {
                self.early.insert(sequence, Vec::new());
                out.deliver.push(packet.to_vec());
            }
            return out;
        }
        out.deliver.push(packet.to_vec());
        self.next = advance(self.next, 1);
        while let Some(held) = self.early.remove(&self.next) {
            if ordered {
                out.deliver.push(held);
            }
            self.next = advance(self.next, 1);
        }
        out
    }
}

struct Pending {
    packet: Vec<u8>,
    sent: Instant,
}

/// Outgoing state of one reliable channel. Sequences are assigned when a packet enters the
/// window; whatever does not fit waits in `queue`, because the receiver drops packets beyond it.
pub struct Sender {
    delivery: u8,
    next: u16,
    /// Packets from `next - in_flight.len()` on; `None` once acknowledged out of order.
    in_flight: VecDeque<Option<Pending>>,
    queue: VecDeque<Vec<u8>>,
    queued_bytes: usize,
}

impl Sender {
    pub fn new(channel_id: u8) -> Self {
        Self {
            delivery: split_lane(channel_id).1,
            next: 0,
            in_flight: VecDeque::new(),
            queue: VecDeque::new(),
            queued_bytes: 0,
        }
    }

    /// Packets not acknowledged yet.
    pub fn len(&self) -> usize {
        self.in_flight.iter().flatten().count() + self.queue.len()
    }

    /// Packets that have not been sent even once (LiteNetLib's `PacketsInQueue`).
    pub fn waiting(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    /// Queues a datagram; the sequence in its header is filled in later.
    pub fn push(&mut self, packet: Vec<u8>) {
        self.queued_bytes += packet.len();
        self.queue.push_back(packet);
    }

    fn take_queued(&mut self) -> Option<Vec<u8>> {
        let packet = self.queue.pop_front()?;
        self.queued_bytes -= packet.len();
        Some(packet)
    }

    /// Moves queued packets into the window and returns the datagrams to send for the first time.
    pub fn send_queued(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if matches!(self.delivery, UNORDERED | ORDERED) {
            while self.in_flight.len() < WINDOW {
                let Some(mut packet) = self.take_queued() else {
                    break;
                };
                packet[1..3].copy_from_slice(&self.next.to_le_bytes());
                self.next = advance(self.next, 1);
                out.push(packet.clone());
                self.in_flight
                    .push_back(Some(Pending { packet, sent: now }));
            }
            return out;
        }
        while let Some(mut packet) = self.take_queued() {
            // Sequence 0 is "nothing received yet" for the other side, so the first one is 1.
            self.next = advance(self.next, 1);
            packet[1..3].copy_from_slice(&self.next.to_le_bytes());
            out.push(packet.clone());
            // Only the newest packet is repeated until it is acknowledged.
            self.in_flight.clear();
            if self.delivery != SEQUENCED {
                self.in_flight
                    .push_back(Some(Pending { packet, sent: now }));
            }
        }
        out
    }

    /// Datagrams that have gone unacknowledged for `delay`.
    pub fn resend(&mut self, now: Instant, delay: Duration) -> Vec<Vec<u8>> {
        let due = |p: &&mut Pending| now.duration_since(p.sent) >= delay;
        self.in_flight
            .iter_mut()
            .flatten()
            .filter(due)
            .map(|pending| {
                pending.sent = now;
                pending.packet.clone()
            })
            .collect()
    }

    /// Applies an acknowledgement: its sequence field and the bytes after the header.
    pub fn acknowledge(&mut self, sequence: u16, bits: &[u8]) {
        if !matches!(self.delivery, UNORDERED | ORDERED) {
            if sequence == self.next {
                self.in_flight.clear();
            }
            return;
        }
        if bits.len() != ACK_BYTES || sequence >= MAX_SEQUENCE {
            return;
        }
        let start = advance(self.next, usize::from(MAX_SEQUENCE) - self.in_flight.len());
        let offset = relative(start, sequence);
        if !(0..WINDOW as i32).contains(&offset) {
            return;
        }
        for (index, slot) in self.in_flight.iter_mut().enumerate() {
            if offset as usize + index >= WINDOW {
                break;
            }
            let (byte, mask) = bit(advance(start, index));
            if bits[byte] & mask != 0 {
                *slot = None;
            }
        }
        while matches!(self.in_flight.front(), Some(None)) {
            self.in_flight.pop_front();
        }
    }
}

struct FragmentSet {
    channel_id: u8,
    total: u16,
    parts: HashMap<u16, Vec<u8>>,
    bytes: usize,
    touched: Instant,
}

/// Reassembles messages split over several packets.
pub struct Fragments {
    sets: HashMap<u16, FragmentSet>,
    bytes: usize,
    /// Most bytes to hold at once.
    pub limit: usize,
    exceeded: bool,
}

impl Default for Fragments {
    fn default() -> Self {
        Self {
            sets: HashMap::new(),
            bytes: 0,
            limit: 32 * 1024 * 1024,
            exceeded: false,
        }
    }
}

impl Fragments {
    /// True once the peer held more unfinished fragments than allowed; it is to be dropped.
    pub fn exceeded(&self) -> bool {
        self.exceeded
    }

    /// Returns the payload `packet` completes: its own, or the message it is the last part of.
    pub fn accept(&mut self, packet: &[u8], now: Instant) -> Option<Vec<u8>> {
        if packet[0] & FRAGMENTED == 0 {
            return Some(packet[HEADER..].to_vec());
        }
        let field = |at: usize| {
            packet
                .get(at..at + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
        };
        let (id, part, total) = (field(4)?, field(6)?, field(8)?);
        if part >= total {
            return None;
        }
        if !self.sets.contains_key(&id) && self.sets.len() >= MAX_FRAGMENT_SETS {
            return None;
        }
        let set = self.sets.entry(id).or_insert_with(|| FragmentSet {
            channel_id: packet[3],
            total,
            parts: HashMap::new(),
            bytes: 0,
            touched: now,
        });
        if set.total != total || set.channel_id != packet[3] || set.parts.contains_key(&part) {
            return None;
        }
        if self.bytes + packet.len() > self.limit {
            self.sets.clear();
            self.bytes = 0;
            self.exceeded = true;
            return None;
        }
        set.parts
            .insert(part, packet[HEADER + FRAGMENT_HEADER..].to_vec());
        set.bytes += packet.len();
        self.bytes += packet.len();
        set.touched = now;
        if set.parts.len() < usize::from(total) {
            return None;
        }
        let mut set = self.sets.remove(&id)?;
        self.bytes -= set.bytes;
        let mut message = Vec::with_capacity(set.bytes);
        for part in 0..total {
            message.extend_from_slice(&set.parts.remove(&part)?);
        }
        Some(message)
    }

    /// Forgets messages whose sender stopped halfway.
    pub fn drop_stale(&mut self, now: Instant) {
        let bytes = &mut self.bytes;
        self.sets.retain(|_, set| {
            let keep = now.duration_since(set.touched) <= FRAGMENT_STALE;
            if !keep {
                *bytes -= set.bytes;
            }
            keep
        });
    }
}

/// Round-trip estimate and the resend delay derived from it (`NetPeer.UpdateRoundTripTime`).
pub struct RoundTrip {
    sum: u64,
    count: u64,
    average: u64,
    delay: Duration,
    ping: u16,
    sent: Option<Instant>,
    last_ping: Instant,
    last_reset: Instant,
}

impl RoundTrip {
    pub fn new(now: Instant) -> Self {
        Self {
            sum: 0,
            count: 0,
            average: 0,
            delay: Duration::from_millis(27),
            ping: 1,
            sent: None,
            last_ping: now,
            last_reset: now,
        }
    }

    pub fn resend_delay(&self) -> Duration {
        self.delay
    }

    fn record(&mut self, elapsed: Duration) {
        self.sum += elapsed.as_millis() as u64;
        self.count += 1;
        self.average = self.sum / self.count;
        self.delay = Duration::from_micros(25_000 + self.average * 2_100);
    }

    /// Returns the sequence of the ping to send, once per interval.
    pub fn tick(&mut self, now: Instant, interval: Duration) -> Option<u16> {
        if now.duration_since(self.last_reset) >= interval * 3 {
            self.last_reset = now;
            self.sum = self.average;
            self.count = 1;
        }
        if now.duration_since(self.last_ping) < interval {
            return None;
        }
        self.last_ping = now;
        self.ping = self.ping.wrapping_add(1);
        if let Some(sent) = self.sent.replace(now) {
            self.record(now.duration_since(sent));
        }
        Some(self.ping)
    }

    pub fn pong(&mut self, sequence: u16, now: Instant) {
        if sequence == self.ping {
            if let Some(sent) = self.sent.take() {
                self.record(now.duration_since(sent));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANNEL: u8 = 25 * 4;
    const DELAY: Duration = Duration::from_millis(27);

    fn packet(channel_id: u8, sequence: u16, body: &[u8]) -> Vec<u8> {
        let mut out = vec![1];
        out.extend_from_slice(&sequence.to_le_bytes());
        out.push(channel_id);
        out.extend_from_slice(body);
        out
    }

    fn sequence_of(packet: &[u8]) -> u16 {
        u16::from_le_bytes([packet[1], packet[2]])
    }

    fn fragment(id: u16, part: u16, total: u16, body: &[u8]) -> Vec<u8> {
        let mut out = packet(CHANNEL | ORDERED, 0, &[]);
        out[0] |= FRAGMENTED;
        for field in [id, part, total] {
            out.extend_from_slice(&field.to_le_bytes());
        }
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_gap_is_not_acknowledged_and_later_packets_wait_for_it() {
        let mut receiver = Receiver::new(CHANNEL | ORDERED);
        let p = |sequence| packet(CHANNEL | ORDERED, sequence, &[sequence as u8]);
        assert_eq!(receiver.receive(0, &p(0)).deliver, [p(0)]);
        let early = receiver.receive(2, &p(2));
        assert!(early.deliver.is_empty());
        let (start, bits) = early.ack.unwrap();
        assert_eq!((start, bits.len(), bits[0]), (0, ACK_BYTES, 0b101));
        let filled = receiver.receive(1, &p(1));
        assert_eq!(filled.deliver, [p(1), p(2)]);
        assert_eq!(filled.ack.unwrap().1[0], 0b111);
        let again = receiver.receive(2, &p(2));
        assert!(again.deliver.is_empty());
        assert!(again.ack.is_some(), "a duplicate means the ack was lost");
    }

    #[test]
    fn unordered_packets_are_delivered_once_on_arrival() {
        let mut receiver = Receiver::new(CHANNEL);
        let p = |sequence| packet(CHANNEL, sequence, &[]);
        assert_eq!(receiver.receive(1, &p(1)).deliver, [p(1)]);
        assert_eq!(receiver.receive(0, &p(0)).deliver, [p(0)]);
        assert!(receiver.receive(1, &p(1)).deliver.is_empty());
        assert_eq!(receiver.receive(2, &p(2)).deliver, [p(2)]);
    }

    #[test]
    fn sequenced_channels_start_at_one_and_keep_only_the_newest() {
        let id = CHANNEL | 3;
        let mut sender = Sender::new(id);
        let mut receiver = Receiver::new(id);
        let now = Instant::now();
        sender.push(packet(id, 0, b"a"));
        sender.push(packet(id, 0, b"b"));
        let sent = sender.send_queued(now);
        assert_eq!(
            sent.iter().map(|p| sequence_of(p)).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(sender.resend(now + DELAY, DELAY), [sent[1].clone()]);
        assert_eq!(receiver.receive(2, &sent[1]).deliver, [sent[1].clone()]);
        let old = receiver.receive(1, &sent[0]);
        assert!(old.deliver.is_empty());
        assert_eq!(old.ack, Some((2, Vec::new())));
        sender.acknowledge(1, &[]);
        assert_eq!(sender.len(), 1);
        sender.acknowledge(2, &[]);
        assert!(sender.is_empty());
        assert!(sender.resend(now + DELAY * 2, DELAY).is_empty());
    }

    #[test]
    fn at_most_one_window_is_in_flight() {
        let id = CHANNEL | ORDERED;
        let mut sender = Sender::new(id);
        let now = Instant::now();
        for _ in 0..WINDOW + 5 {
            sender.push(packet(id, 0, &[]));
        }
        assert_eq!(sender.send_queued(now).len(), WINDOW);
        assert!(sender.send_queued(now).is_empty());
        assert_eq!(sender.queued_bytes(), 5 * HEADER);
        // Everything but the first packet arrived: the window cannot move yet.
        let mut bits = [0xFF; ACK_BYTES];
        bits[0] = 0xFE;
        sender.acknowledge(0, &bits);
        assert!(sender.send_queued(now).is_empty());
        assert_eq!(sender.resend(now + DELAY, DELAY).len(), 1);
        sender.acknowledge(0, &[0xFF; ACK_BYTES]);
        assert_eq!(sender.send_queued(now).len(), 5);
        assert_eq!(sender.len(), 5);
    }

    #[test]
    fn everything_arrives_in_order_over_a_lossy_link_across_the_sequence_wrap() {
        let id = CHANNEL | ORDERED;
        let (mut sender, mut receiver) = (Sender::new(id), Receiver::new(id));
        let mut now = Instant::now();
        let total = u32::from(MAX_SEQUENCE) + 1000;
        let mut state = 0x2545_F491u32;
        let mut lost = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state < u32::MAX / 5
        };
        for value in 0..total {
            sender.push(packet(id, 0, &value.to_le_bytes()));
        }
        let mut expected = 0u32;
        let mut rounds = 0;
        while !sender.is_empty() {
            rounds += 1;
            assert!(rounds < 20_000, "stuck after {expected} messages");
            now += DELAY;
            let mut wire = sender.resend(now, DELAY);
            wire.extend(sender.send_queued(now));
            wire.reverse();
            for data in wire {
                if lost() {
                    continue;
                }
                let received = receiver.receive(sequence_of(&data), &data);
                for message in received.deliver {
                    assert_eq!(message[HEADER..], expected.to_le_bytes());
                    expected += 1;
                }
                if let Some((sequence, bits)) = received.ack.filter(|_| !lost()) {
                    sender.acknowledge(sequence, &bits);
                }
            }
        }
        assert_eq!(expected, total);
    }

    #[test]
    fn malformed_acknowledgements_are_ignored() {
        let id = CHANNEL | ORDERED;
        let mut sender = Sender::new(id);
        sender.push(packet(id, 0, &[]));
        sender.send_queued(Instant::now());
        sender.acknowledge(0, &[]);
        sender.acknowledge(0, &[0xFF; 3]);
        sender.acknowledge(5, &[0xFF; ACK_BYTES]);
        sender.acknowledge(MAX_SEQUENCE, &[0xFF; ACK_BYTES]);
        assert_eq!(sender.len(), 1);
    }

    #[test]
    fn fragments_are_joined_in_part_order() {
        let mut fragments = Fragments::default();
        let now = Instant::now();
        assert_eq!(fragments.accept(&fragment(7, 1, 2, b"b"), now), None);
        assert_eq!(fragments.accept(&fragment(7, 1, 2, b"x"), now), None);
        assert_eq!(fragments.accept(&fragment(7, 0, 3, b"x"), now), None);
        assert_eq!(
            fragments.accept(&fragment(7, 0, 2, b"a"), now).unwrap(),
            b"ab"
        );
        assert_eq!((fragments.sets.len(), fragments.bytes), (0, 0));
        for bad in [fragment(1, 0, 0, b""), fragment(1, 2, 2, b"")] {
            assert_eq!(fragments.accept(&bad, now), None);
        }
        assert_eq!(fragments.accept(&fragment(1, 0, 2, b"")[..9], now), None);
        assert!(fragments.sets.is_empty());
    }

    #[test]
    fn unfinished_fragments_are_bounded() {
        let mut fragments = Fragments::default();
        let now = Instant::now();
        fragments.accept(&fragment(1, 0, 2, b"a"), now);
        fragments.drop_stale(now + FRAGMENT_STALE);
        assert_eq!(fragments.sets.len(), 1);
        fragments.drop_stale(now + FRAGMENT_STALE + Duration::from_millis(1));
        assert_eq!((fragments.sets.len(), fragments.bytes), (0, 0));
        let body = vec![0; 60_000];
        let mut part = 0;
        while !fragments.exceeded() {
            fragments.accept(&fragment(2, part, u16::MAX, &body), now);
            part += 1;
        }
        assert!(usize::from(part) * body.len() > fragments.limit);
        assert_eq!((fragments.sets.len(), fragments.bytes), (0, 0));
    }

    #[test]
    fn the_resend_delay_follows_the_round_trip_time() {
        const INTERVAL: Duration = Duration::from_millis(1500);
        let start = Instant::now();
        let mut trip = RoundTrip::new(start);
        assert_eq!(trip.resend_delay(), DELAY);
        assert_eq!(trip.tick(start, INTERVAL), None);
        let sent = start + INTERVAL;
        assert_eq!(trip.tick(sent, INTERVAL), Some(2));
        trip.pong(1, sent + Duration::from_millis(5));
        assert_eq!(trip.resend_delay(), DELAY);
        trip.pong(2, sent + Duration::from_millis(100));
        assert_eq!(trip.resend_delay(), Duration::from_millis(235));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// `NetUtils.RelativeSequenceNumber`, written down from the C# source.
    fn official_relative(number: i32, expected: i32) -> i32 {
        (number - expected + 32768 + 16384) % 32768 - 16384
    }

    #[kani::proof]
    fn the_sequence_ring_is_that_of_the_official_transport() {
        let (a, b): (u16, u16) = (kani::any(), kani::any());
        kani::assume(a < MAX_SEQUENCE && b < MAX_SEQUENCE);
        let distance = relative(a, b);
        assert_eq!(distance, official_relative(i32::from(a), i32::from(b)));
        assert!((-16384..16384).contains(&distance));
        if distance >= 0 {
            assert_eq!(advance(b, distance as usize), a);
        }
    }

    #[kani::proof]
    fn every_packet_in_a_window_has_its_own_bit() {
        let (start, i, j): (u16, usize, usize) = (kani::any(), kani::any(), kani::any());
        kani::assume(start < MAX_SEQUENCE && i < j && j < WINDOW);
        let (a, b) = (bit(advance(start, i)), bit(advance(start, j)));
        assert!(a.0 < ACK_BYTES && b.0 < ACK_BYTES);
        assert!(a != b);
    }

    /// The official receiver takes one packet more than this one at the far end of the window. No
    /// sender that keeps to the window sends it.
    #[kani::proof]
    fn the_one_packet_only_the_official_receiver_takes_is_never_sent() {
        let (first, received, ahead): (u16, usize, usize) = (kani::any(), kani::any(), kani::any());
        kani::assume(first < MAX_SEQUENCE && received <= WINDOW && ahead < WINDOW);
        let next = advance(first, received);
        assert!(relative(advance(first, ahead), next) < WINDOW as i32);
    }
}
