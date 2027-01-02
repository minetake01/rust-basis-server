//! Avatar messages for one receiver, packed into compressed bundles.

use basis_protocol::bundle::{build_groups, Zstd};
use basis_protocol::{COMPRESSED_AVATAR_BUNDLE_CHANNEL, DELTA_AVATAR_CHANNEL};
use std::ops::AddAssign;

/// Channel and content.
pub type Message<'a> = (u8, &'a [u8]);

/// When and how messages are bundled.
pub struct Bundling {
    pub min_messages: usize,
    /// Uncompressed; less is not worth it.
    pub min_bytes: usize,
    /// Largest finished bundle.
    pub max_bytes: usize,
    /// How small messages are expected to get. A bundle that turns out too large was for nothing.
    pub ratio: f32,
    pub zstd: Zstd,
}

/// What was sent, for telemetry.
#[derive(Default)]
pub struct Totals {
    pub bundles: u64,
    pub bundled_messages: u64,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
    pub single_messages: u64,
}

impl AddAssign for Totals {
    fn add_assign(&mut self, more: Self) {
        self.bundles += more.bundles;
        self.bundled_messages += more.bundled_messages;
        self.raw_bytes += more.raw_bytes;
        self.wire_bytes += more.wire_bytes;
        self.single_messages += more.single_messages;
    }
}

fn raw_size(messages: &[Message<'_>]) -> usize {
    messages.iter().map(|(_, content)| content.len() + 4).sum()
}

fn bundle(messages: &[Message<'_>], zstd: Zstd) -> Option<Vec<u8>> {
    let mut groups: Vec<(u8, Vec<&[u8]>)> = Vec::new();
    for (channel, content) in messages {
        match groups.last_mut() {
            Some((last, contents)) if last == channel => contents.push(content),
            _ => groups.push((*channel, vec![content])),
        }
    }
    build_groups(&groups, zstd)
}

/// Sends messages to one receiver, as bundles where that pays off. Without Zstd it does not: LZ4 is
/// only used to store them, and the transport merges what is sent singly.
pub fn pack(
    messages: &mut [Message<'_>],
    bundling: Option<&Bundling>,
    mut send: impl FnMut(u8, &[u8]),
) -> Totals {
    let mut totals = Totals::default();
    let mut alone = &*messages;
    if let Some(b) = bundling.filter(|b| b.zstd.enabled) {
        let plain = |channel: u8| channel == DELTA_AVATAR_CHANNEL && !b.zstd.deltas;
        messages.sort_by_key(|(channel, _)| (plain(*channel), *channel));
        let count = messages.partition_point(|(channel, _)| !plain(*channel));
        let (mut rest, others) = messages.split_at(count);
        let mut ratio = b.ratio;
        while rest.len() >= b.min_messages {
            let mut size = 0;
            let fits = |message: &&Message<'_>| {
                size += message.1.len() + 4;
                size as f32 * ratio <= b.max_bytes as f32 && size < usize::from(u16::MAX)
            };
            let count = rest.iter().take_while(fits).count().max(1);
            let raw = raw_size(&rest[..count]);
            if raw < b.min_bytes {
                break;
            }
            match bundle(&rest[..count], b.zstd) {
                Some(done) if done.len() <= b.max_bytes => {
                    ratio = ratio.max(done.len() as f32 / raw as f32);
                    totals.bundles += 1;
                    totals.bundled_messages += count as u64;
                    totals.raw_bytes += raw as u64;
                    totals.wire_bytes += done.len() as u64;
                    send(COMPRESSED_AVATAR_BUNDLE_CHANNEL, &done);
                    rest = &rest[count..];
                }
                Some(large) if count > 1 => {
                    ratio = (ratio * 1.1).max(large.len() as f32 / raw as f32 * 1.05);
                }
                _ => {
                    totals.single_messages += 1;
                    send(rest[0].0, rest[0].1);
                    rest = &rest[1..];
                }
            }
        }
        for (channel, content) in rest {
            send(*channel, content);
        }
        totals.single_messages += rest.len() as u64;
        alone = others;
    }
    totals.single_messages += alone.len() as u64;
    for (channel, content) in alone {
        send(*channel, content);
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUNDLING: Bundling = Bundling {
        min_messages: 2,
        min_bytes: 16,
        max_bytes: 200,
        ratio: 0.6,
        zstd: Zstd {
            enabled: true,
            deltas: false,
            level: -2,
        },
    };

    type Owned = (u8, Vec<u8>);

    fn sent(messages: &[Owned]) -> Vec<Owned> {
        let mut out = Vec::new();
        let mut messages: Vec<Message<'_>> = messages.iter().map(|(c, m)| (*c, &m[..])).collect();
        pack(&mut messages, Some(&BUNDLING), |channel, content| {
            out.push((channel, content.to_vec()));
        });
        out
    }

    /// Everything that arrives, whether bundled or not.
    fn received(sent: Vec<Owned>) -> Vec<Owned> {
        let unpack = |message: Owned| match message {
            (COMPRESSED_AVATAR_BUNDLE_CHANNEL, bundle) => {
                assert!(bundle.len() <= BUNDLING.max_bytes);
                basis_protocol::bundle::decode(&bundle).unwrap()
            }
            message => vec![message],
        };
        sent.into_iter().flat_map(unpack).collect()
    }

    #[test]
    fn everything_arrives_once_in_packets_of_the_right_size() {
        let mut seed = 0x9E37_79B9u32;
        for round in 0..200 {
            let mut expected = Vec::new();
            for index in 0..round % 60 {
                let channel = [12, 13, 30, 47][index % 4];
                // Compressible and incompressible, up to larger than a packet.
                let content: Vec<u8> = (0..index * 5)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        if round % 2 == 0 {
                            seed as u8
                        } else {
                            7
                        }
                    })
                    .collect();
                expected.push((channel, content));
            }
            let sent = sent(&expected);
            expected.sort_by_key(|(channel, _)| (*channel == DELTA_AVATAR_CHANNEL, *channel));
            assert_eq!(received(sent), expected);
        }
    }

    #[test]
    fn few_or_small_messages_stay_single() {
        for messages in [
            vec![(12, vec![1; 40])],
            vec![(12, vec![2; 2]), (12, vec![3; 2])],
        ] {
            assert_eq!(sent(&messages), messages);
        }
    }
}
