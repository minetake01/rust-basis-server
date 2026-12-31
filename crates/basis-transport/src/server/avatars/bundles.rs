//! Avatar messages on their way to each receiver, packed into compressed bundles.

use basis_protocol::bundle::{build_groups, Zstd};
use basis_protocol::COMPRESSED_AVATAR_BUNDLE_CHANNEL;
use std::collections::HashMap;
use std::net::SocketAddr;

/// Channel and content.
pub type Message = (u8, Vec<u8>);

/// When and how messages are bundled.
pub struct Bundling {
    pub min_messages: usize,
    /// Uncompressed; less is not worth it.
    pub min_bytes: usize,
    /// Largest finished bundle.
    pub max_bytes: usize,
    pub zstd: Zstd,
}

#[derive(Default)]
pub struct BundleQueue {
    pending: HashMap<SocketAddr, Vec<Message>>,
    pub totals: Totals,
}

/// What went through the queue, for telemetry.
#[derive(Default)]
pub struct Totals {
    pub bundles: u64,
    pub bundled_messages: u64,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
    pub single_messages: u64,
}

fn raw_size(messages: &[Message]) -> usize {
    messages.iter().map(|(_, content)| content.len() + 4).sum()
}

fn bundle(messages: &[Message], zstd: Zstd) -> Option<Vec<u8>> {
    let mut groups: Vec<(u8, Vec<Vec<u8>>)> = Vec::new();
    for (channel, content) in messages {
        match groups.last_mut() {
            Some((last, contents)) if last == channel => contents.push(content.clone()),
            _ => groups.push((*channel, vec![content.clone()])),
        }
    }
    build_groups(&groups, zstd)
}

impl BundleQueue {
    pub fn push(&mut self, target: SocketAddr, channel: u8, content: Vec<u8>) {
        self.pending
            .entry(target)
            .or_default()
            .push((channel, content));
    }

    pub fn targets(&self) -> Vec<SocketAddr> {
        self.pending.keys().copied().collect()
    }

    /// Takes the messages for one receiver, as bundles where that pays off.
    pub fn take(&mut self, target: SocketAddr, bundling: Option<&Bundling>) -> Vec<Message> {
        let mut messages = self.pending.remove(&target).unwrap_or_default();
        let totals = &mut self.totals;
        let Some(b) = bundling else {
            totals.single_messages += messages.len() as u64;
            return messages;
        };
        messages.sort_by_key(|(channel, _)| *channel);
        let mut out = Vec::new();
        let mut rest = &messages[..];
        // A first guess at how well messages compress.
        let mut ratio = 0.6;
        while rest.len() >= b.min_messages {
            let mut size = 0;
            let fits = |message: &&Message| {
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
                    ratio = done.len() as f32 / raw as f32;
                    totals.bundles += 1;
                    totals.bundled_messages += count as u64;
                    totals.raw_bytes += raw as u64;
                    totals.wire_bytes += done.len() as u64;
                    out.push((COMPRESSED_AVATAR_BUNDLE_CHANNEL, done));
                    rest = &rest[count..];
                }
                Some(large) if count > 1 => {
                    ratio = (ratio * 1.1).max(large.len() as f32 / raw as f32 * 1.05);
                }
                _ => {
                    totals.single_messages += 1;
                    out.push(rest[0].clone());
                    rest = &rest[1..];
                }
            }
        }
        totals.single_messages += rest.len() as u64;
        out.extend_from_slice(rest);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUNDLING: Bundling = Bundling {
        min_messages: 2,
        min_bytes: 16,
        max_bytes: 200,
        zstd: Zstd {
            enabled: true,
            deltas: false,
            level: -2,
        },
    };

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    /// Everything that arrives, whether bundled or not.
    fn received(sent: Vec<Message>) -> Vec<Message> {
        let unpack = |message: Message| match message {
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
            let mut queue = BundleQueue::default();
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
                queue.push(addr(1), channel, content.clone());
                expected.push((channel, content));
            }
            expected.sort_by_key(|(channel, _)| *channel);
            assert_eq!(received(queue.take(addr(1), Some(&BUNDLING))), expected);
        }
    }

    #[test]
    fn few_or_small_messages_stay_single_and_receivers_apart() {
        let mut queue = BundleQueue::default();
        queue.push(addr(1), 12, vec![1; 40]);
        queue.push(addr(2), 12, vec![2; 2]);
        queue.push(addr(2), 12, vec![3; 2]);
        let one = queue.take(addr(1), Some(&BUNDLING));
        assert_eq!(one, [(12, vec![1; 40])]);
        let small = queue.take(addr(2), Some(&BUNDLING));
        assert_eq!(small, [(12, vec![2; 2]), (12, vec![3; 2])]);
        assert!(queue.targets().is_empty());
    }
}
