//! Avatar messages for one receiver, packed into compressed bundles.

use basis_protocol::bundle::{Builder, Message, Zstd};
use basis_protocol::{COMPRESSED_AVATAR_BUNDLE_CHANNEL, DELTA_AVATAR_CHANNEL};
use std::ops::AddAssign;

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

impl Bundling {
    /// Whether messages of this channel get smaller in a bundle. Deltas do not, unless Zstd is to be
    /// used for them: LZ4 only stores them here, and the transport merges what is sent singly.
    pub fn suits(&self, channel: u8) -> bool {
        self.zstd.enabled && (channel != DELTA_AVATAR_CHANNEL || self.zstd.deltas)
    }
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
    messages
        .iter()
        .map(|message| message.content.len() + 4)
        .sum()
}

/// Sends messages to one receiver in bundles, except for those with which that does not pay off.
pub fn pack(
    messages: &mut [Message<'_>],
    b: &Bundling,
    builder: &mut Builder,
    mut send: impl FnMut(u8, &[u8]),
) -> Totals {
    let mut totals = Totals::default();
    messages.sort_by_key(|message| message.channel);
    let mut rest = &*messages;
    let mut ratio = b.ratio;
    let mut alone = Vec::new();
    let mut send_alone = |message: &Message<'_>, send: &mut dyn FnMut(u8, &[u8])| {
        alone.clear();
        message.write(&mut alone);
        send(message.channel, &alone);
    };
    while rest.len() >= b.min_messages {
        let mut size = 0;
        let fits = |message: &&Message<'_>| {
            size += message.content.len() + 4;
            size as f32 * ratio <= b.max_bytes as f32 && size < usize::from(u16::MAX)
        };
        let count = rest.iter().take_while(fits).count().max(1);
        let raw = raw_size(&rest[..count]);
        if raw < b.min_bytes {
            break;
        }
        match builder.build(&rest[..count], b.zstd) {
            Some(done) if done.len() <= b.max_bytes => {
                ratio = ratio.max(done.len() as f32 / raw as f32);
                totals.bundles += 1;
                totals.bundled_messages += count as u64;
                totals.raw_bytes += raw as u64;
                totals.wire_bytes += done.len() as u64;
                send(COMPRESSED_AVATAR_BUNDLE_CHANNEL, done);
                rest = &rest[count..];
            }
            Some(large) if count > 1 => {
                ratio = (ratio * 1.1).max(large.len() as f32 / raw as f32 * 1.05);
            }
            _ => {
                totals.single_messages += 1;
                send_alone(&rest[0], &mut send);
                rest = &rest[1..];
            }
        }
    }
    totals.single_messages += rest.len() as u64;
    for message in rest {
        send_alone(message, &mut send);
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
        let mut messages: Vec<Message<'_>> = messages
            .iter()
            .map(|(channel, content)| Message::from((*channel, &content[..])))
            .collect();
        let builder = &mut Builder::default();
        pack(&mut messages, &BUNDLING, builder, |channel, content| {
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
            expected.sort_by_key(|(channel, _)| *channel);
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
