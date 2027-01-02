//! Avatar bundle framing compatible with BasisNetworkCommons.CompressedAvatarBundleChannel.

use crate::lz4;

pub const BUNDLE_HEADER: usize = 3;
pub const CODEC_LZ4: u8 = 0;
pub const CODEC_ZSTD_DICT: u8 = 1;
const CODEC_BITS: u8 = 3;
const CODEC_MASK: u8 = (1 << CODEC_BITS) - 1;
const MAX_DICT_GENERATION: u8 = 0x1F;

/// Packs the codec id and Zstd dictionary generation into a bundle flags byte.
pub fn pack_flags(codec: u8, dictionary_generation: u8) -> u8 {
    (codec & CODEC_MASK) | ((dictionary_generation & MAX_DICT_GENERATION) << CODEC_BITS)
}

pub fn codec_of(flags: u8) -> u8 {
    flags & CODEC_MASK
}

pub fn dict_generation_of(flags: u8) -> u8 {
    (flags >> CODEC_BITS) & MAX_DICT_GENERATION
}

/// When bundles are compressed with Zstd instead of LZ4.
#[derive(Clone, Copy)]
pub struct Zstd {
    pub enabled: bool,
    /// Also for bundles that hold nothing but deltas.
    pub deltas: bool,
    pub level: i32,
}

/// A message that many receivers get, and what only one of them gets in it.
#[derive(Clone, Copy)]
pub struct Message<'a> {
    pub channel: u8,
    pub content: &'a [u8],
    /// Where in the content to put which byte.
    pub own: Option<(usize, u8)>,
}

impl<'a> From<(u8, &'a [u8])> for Message<'a> {
    fn from((channel, content): (u8, &'a [u8])) -> Self {
        Self {
            channel,
            content,
            own: None,
        }
    }
}

impl Message<'_> {
    /// Appends the content as this receiver gets it.
    pub fn write(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.extend_from_slice(self.content);
        if let Some((place, byte)) = self.own {
            out[start + place] = byte;
        }
    }

    fn byte(&self, place: usize) -> Option<u8> {
        let byte = *self.content.get(place)?;
        let own = self.own.filter(|(own, _)| *own == place);
        Some(own.map_or(byte, |(_, own)| own))
    }
}

/// Makes bundles, one after the other in the same memory.
#[derive(Default)]
pub struct Builder {
    raw: Vec<u8>,
    bundle: Vec<u8>,
}

impl Builder {
    /// Messages with the same channel should follow each other. `None` if there are none, or more
    /// than fit in a bundle.
    pub fn build(&mut self, messages: &[Message<'_>], zstd: Zstd) -> Option<&[u8]> {
        let raw = &mut self.raw;
        raw.clear();
        let mut rest = messages;
        while let Some(first) = rest.first() {
            let channel = first.channel;
            let same = |message: &&Message<'_>| message.channel == channel;
            let count = rest.iter().take(255).take_while(same).count();
            let (group, others) = rest.split_at(count);
            rest = others;
            raw.extend_from_slice(&[channel, count as u8]);
            for message in group {
                let length = u16::try_from(message.content.len()).ok()?;
                raw.extend_from_slice(&length.to_le_bytes());
            }
            if channel == 30 {
                let longest = group.iter().map(|message| message.content.len()).max();
                for place in 0..longest.unwrap_or(0) {
                    raw.extend(group.iter().filter_map(|message| message.byte(place)));
                }
            } else {
                group.iter().for_each(|message| message.write(raw));
            }
        }
        let size = u16::try_from(raw.len()).ok().filter(|size| *size > 0)?;
        let size = size.to_le_bytes();
        let keyframe = messages.iter().any(|message| message.channel != 30);
        let out = &mut self.bundle;
        out.clear();
        if zstd.enabled && (keyframe || zstd.deltas) {
            let flags = pack_flags(CODEC_ZSTD_DICT, crate::zstd_dict::GENERATION);
            out.extend_from_slice(&[flags, size[0], size[1]]);
            if crate::zstd_dict::compress(raw, zstd.level, out) {
                return Some(out);
            }
            out.clear();
        }
        out.extend_from_slice(&[pack_flags(CODEC_LZ4, 0), size[0], size[1]]);
        out.extend_from_slice(&lz4::encode_literal_block(raw));
        Some(out)
    }
}

/// Parses a bundle into its flags, declared raw length, and body.
pub fn parse(data: &[u8]) -> Option<(u8, u16, &[u8])> {
    if data.len() < BUNDLE_HEADER {
        return None;
    }
    let raw_len = u16::from_le_bytes([data[1], data[2]]);
    Some((data[0], raw_len, &data[BUNDLE_HEADER..]))
}

/// Decodes a bundle into `(channel, payload)` groups.
pub fn decode(data: &[u8]) -> Option<Vec<(u8, Vec<u8>)>> {
    let (flags, raw_len, body) = parse(data)?;
    let raw = match codec_of(flags) {
        CODEC_LZ4 => lz4::decode_block(body, raw_len as usize)?,
        CODEC_ZSTD_DICT if dict_generation_of(flags) == crate::zstd_dict::GENERATION => {
            crate::zstd_dict::decompress(body, raw_len as usize)?
        }
        _ => return None,
    };
    if raw.len() != raw_len as usize {
        return None;
    }
    let mut groups = Vec::new();
    let mut index = 0usize;
    while index < raw.len() {
        let channel = *raw.get(index)?;
        index += 1;
        let count = *raw.get(index)? as usize;
        index += 1;
        if count == 0 {
            return None;
        }
        let mut lengths = Vec::with_capacity(count);
        for _ in 0..count {
            if index + 2 > raw.len() {
                return None;
            }
            lengths.push(u16::from_le_bytes([raw[index], raw[index + 1]]) as usize);
            index += 2;
        }
        if channel == 30 {
            let total: usize = lengths.iter().sum();
            let end = index + total;
            let columns = raw.get(index..end)?;
            let max_len = lengths.iter().copied().max().unwrap_or(0);
            let mut bodies = vec![Vec::with_capacity(0); count];
            let mut column = 0usize;
            for offset in 0..max_len {
                for (body, len) in bodies.iter_mut().zip(&lengths) {
                    if offset < *len {
                        body.push(*columns.get(column)?);
                        column += 1;
                    }
                }
            }
            index = end;
            for body in bodies {
                groups.push((channel, body));
            }
        } else {
            for len in lengths {
                let end = index + len;
                let payload = raw.get(index..end)?.to_vec();
                index = end;
                groups.push((channel, payload));
            }
        }
    }
    Some(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_groups(groups: &[(u8, Vec<Vec<u8>>)], zstd: Zstd) -> Option<Vec<u8>> {
        let messages = groups.iter().flat_map(|(channel, payloads)| {
            let payloads = payloads.iter();
            payloads.map(|payload| Message::from((*channel, &payload[..])))
        });
        let messages: Vec<Message<'_>> = messages.collect();
        let mut builder = Builder::default();
        // What an earlier bundle has left behind must not matter.
        builder.build(&[Message::from((9, &[1; 99][..]))], zstd);
        builder.build(&messages, zstd).map(<[u8]>::to_vec)
    }

    const ZSTD: Zstd = Zstd {
        enabled: true,
        deltas: false,
        level: -2,
    };

    #[test]
    fn a_receiver_gets_its_own_byte() {
        for channel in [12, 30] {
            let own = |place| Message {
                channel,
                content: b"shared",
                own: Some((place, b'!')),
            };
            let mut builder = Builder::default();
            let bundle = builder.build(&[own(1), own(5)], ZSTD).unwrap();
            let expected = [b"s!ared", b"share!"].map(|text| (channel, text.to_vec()));
            assert_eq!(decode(bundle).unwrap(), expected);
        }
    }

    #[test]
    fn single_message_bundle_round_trips() {
        let bundle = build_groups(&[(12, vec![b"avatar payload".to_vec()])], ZSTD).unwrap();
        let (flags, raw_len, _) = parse(&bundle).unwrap();
        assert_eq!(codec_of(flags), CODEC_ZSTD_DICT);
        assert_eq!(dict_generation_of(flags), crate::zstd_dict::GENERATION);
        assert!(raw_len >= 4);
        assert_eq!(
            decode(&bundle),
            Some(vec![(12, b"avatar payload".to_vec())])
        );
    }

    #[test]
    fn multi_group_bundle_round_trips() {
        let bundle = build_groups(
            &[
                (12, vec![b"one".to_vec(), b"two".to_vec()]),
                (13, vec![b"three".to_vec()]),
            ],
            ZSTD,
        )
        .unwrap();
        assert_eq!(
            decode(&bundle),
            Some(vec![
                (12, b"one".to_vec()),
                (12, b"two".to_vec()),
                (13, b"three".to_vec())
            ])
        );
    }

    #[test]
    fn delta_groups_are_column_transposed_and_round_trip() {
        let bundle = build_groups(&[(30, vec![b"abc".to_vec(), b"de".to_vec()])], ZSTD).unwrap();
        assert_eq!(
            decode(&bundle),
            Some(vec![(30, b"abc".to_vec()), (30, b"de".to_vec())])
        );
    }

    #[test]
    fn flags_pack_codec_and_dictionary_generation() {
        let flags = pack_flags(CODEC_ZSTD_DICT, 7);
        assert_eq!(codec_of(flags), CODEC_ZSTD_DICT);
        assert_eq!(dict_generation_of(flags), 7);
        let lz4 = pack_flags(CODEC_LZ4, 0);
        assert_eq!(codec_of(lz4), CODEC_LZ4);
        assert_eq!(dict_generation_of(lz4), 0);
    }

    #[test]
    fn rejects_truncated_and_oversize() {
        assert!(parse(&[0, 1]).is_none());
        let oversize = vec![0u8; u16::MAX as usize + 1];
        assert!(build_groups(&[(12, vec![oversize])], ZSTD).is_none());
    }
}
