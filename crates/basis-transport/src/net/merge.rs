//! Small packets for one client, sent as one: the sending half of LiteNetLib's `CompactMerge`. Most
//! of what a packet costs does not depend on its size.

use super::packet::{self, Part, LONG, WHOLE_PACKET};
use basis_clock::Instant;

/// LiteNetLib: a packet that would leave less room than this is sent by itself.
const SPARE: usize = 20;
const LAST_CHANNEL: u8 = WHOLE_PACKET - 1;

#[derive(Default)]
pub struct Merge {
    data: Vec<u8>,
    count: usize,
    since: Option<Instant>,
}

impl Merge {
    /// Since when something has been waiting to be sent.
    pub fn since(&self) -> Option<Instant> {
        self.since
    }

    /// What was added last has been waiting since then, if it is still here.
    pub fn heard(&mut self, then: Instant) {
        self.since = self.since.map(|since| since.min(then));
    }

    /// Adds a packet of connection `number`. `send` gets what does not fit in `largest` bytes with it.
    pub fn add(
        &mut self,
        part: &Part<'_>,
        number: u8,
        largest: usize,
        send: &mut impl FnMut(&[u8]),
    ) {
        let (tag, content) = match *part {
            Part::Message(channel, content) => (channel, content),
            Part::Packet(packet) => (WHOLE_PACKET, packet),
        };
        let long = content.len() > usize::from(u8::MAX);
        let size = content.len() + if long { 3 } else { 2 };
        let alone = 1 + size + SPARE >= largest;
        match *part {
            Part::Message(channel, content) if alone || channel > LAST_CHANNEL => {
                let head = [packet::head(packet::UNRELIABLE, number), channel];
                send(&[&head[..], content].concat());
                return;
            }
            Part::Packet(packet) if alone => {
                // It has its place in a sequence, so what came before goes first.
                self.send(number, send);
                send(packet);
                return;
            }
            _ => {}
        }
        if self.data.len() + size > largest {
            self.send(number, send);
        }
        if self.data.is_empty() {
            self.data.push(packet::head(packet::COMPACT_MERGED, number));
            self.since = Some(Instant::now());
        }
        let length = (content.len() as u16).to_le_bytes();
        if long {
            self.data.push(tag | LONG);
            self.data.extend_from_slice(&length);
        } else {
            self.data.extend_from_slice(&[tag, length[0]]);
        }
        self.data.extend_from_slice(content);
        self.count += 1;
    }

    /// Sends what there is. A single packet goes out as it is.
    pub fn send(&mut self, number: u8, send: &mut impl FnMut(&[u8])) {
        if self.count > 1 {
            send(&self.data);
        } else if self.count == 1 {
            let tag = self.data[1];
            let mut start = if tag & LONG == 0 { 3 } else { 4 };
            if tag & WHOLE_PACKET == 0 {
                // Its header takes the place of the tag and the length.
                start -= 2;
                self.data[start] = packet::head(packet::UNRELIABLE, number);
                self.data[start + 1] = tag & LAST_CHANNEL;
            }
            send(&self.data[start..]);
        }
        self.data.clear();
        self.count = 0;
        self.since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The packets that go out when these are added.
    fn sent(parts: &[Part<'_>], largest: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut send = |data: &[u8]| {
            assert!(data.len() <= largest);
            out.push(data.to_vec());
        };
        let mut merge = Merge::default();
        for part in parts {
            merge.add(part, 2, largest, &mut send);
        }
        assert_eq!(merge.since().is_none(), merge.data.is_empty());
        merge.send(2, &mut send);
        assert!(merge.since().is_none());
        merge.send(2, &mut send);
        out
    }

    #[test]
    fn one_packet_goes_out_as_it_is() {
        for length in [0, 1, 255, 256, 900] {
            let content = vec![7; length];
            let plain = [&[packet::head(packet::UNRELIABLE, 2), 9][..], &content].concat();
            assert_eq!(sent(&[Part::Message(9, &content)], 1024), [plain]);
            let packet = [&[packet::CHANNELED, 0, 0, 2][..], &content].concat();
            let whole = sent(&[Part::Packet(&packet)], 1024);
            assert_eq!(whole, [packet]);
        }
    }

    #[test]
    fn everything_arrives_once_and_in_order() {
        let mut seed = 0x9E37_79B9u32;
        for _ in 0..300 {
            let mut next = |below: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as usize % below
            };
            let contents: Vec<(bool, Vec<u8>)> = (0..next(40))
                .map(|index| (next(2) == 0, vec![index as u8; 4 + next(290)]))
                .collect();
            let parts: Vec<Part<'_>> = contents
                .iter()
                .map(|(message, content)| match message {
                    true => Part::Message(content[0], content),
                    false => Part::Packet(content),
                })
                .collect();
            let packets = sent(&parts, 300);
            let arrived = packets.iter().flat_map(|data| match packet::kind(data) {
                Some(packet::COMPACT_MERGED) if data.len() > 1 && data[0] >> 5 == 2 => {
                    packet::split_compact(data)
                }
                Some(packet::UNRELIABLE) if data[0] >> 5 == 2 => {
                    vec![Part::Message(data[1], &data[2..])]
                }
                _ => vec![Part::Packet(data)],
            });
            let arrived: Vec<Part<'_>> = arrived.collect();
            let of = |parts: &[Part<'_>], whole: bool| -> Vec<u8> {
                let parts = parts.iter().filter_map(|part| match part {
                    Part::Packet(data) => whole.then(|| data[0]),
                    Part::Message(channel, _) => (!whole).then_some(*channel),
                });
                parts.collect()
            };
            assert_eq!(arrived.len(), parts.len());
            assert_eq!(of(&arrived, true), of(&parts, true), "in order");
            let (mut got, mut wanted) = (of(&arrived, false), of(&parts, false));
            got.sort_unstable();
            wanted.sort_unstable();
            assert_eq!(got, wanted);
        }
    }

    #[test]
    fn channels_that_do_not_fit_in_a_tag_are_sent_apart() {
        let parts = [Part::Message(1, &[5]), Part::Message(64, &[6])];
        let head = packet::head(packet::UNRELIABLE, 2);
        assert_eq!(sent(&parts, 1024), [[head, 64, 6], [head, 1, 5]]);
    }
}
