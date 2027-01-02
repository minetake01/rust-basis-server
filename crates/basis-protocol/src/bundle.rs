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

/// Makes bundles, one after the other in the same memory.
#[derive(Default)]
pub struct Builder {
    raw: Vec<u8>,
    bundle: Vec<u8>,
}

impl Builder {
    /// Messages with the same channel should follow each other. `None` if there are none, or more
    /// than fit in a bundle.
    pub fn build(&mut self, messages: &[(u8, &[u8])], zstd: Zstd) -> Option<&[u8]> {
        let raw = &mut self.raw;
        raw.clear();
        let mut rest = messages;
        while let Some((channel, _)) = rest.first() {
            let same = |(other, _): &&(u8, &[u8])| other == channel;
            let count = rest.iter().take(255).take_while(same).count();
            let (group, others) = rest.split_at(count);
            rest = others;
            raw.extend_from_slice(&[*channel, count as u8]);
            for (_, payload) in group {
                let length = u16::try_from(payload.len()).ok()?;
                raw.extend_from_slice(&length.to_le_bytes());
            }
            if *channel == 30 {
                let longest = group.iter().map(|(_, payload)| payload.len()).max();
                for offset in 0..longest.unwrap_or(0) {
                    raw.extend(group.iter().filter_map(|(_, payload)| payload.get(offset)));
                }
            } else {
                for (_, payload) in group {
                    raw.extend_from_slice(payload);
                }
            }
        }
        let size = u16::try_from(raw.len()).ok().filter(|size| *size > 0)?;
        let size = size.to_le_bytes();
        let keyframe = messages.iter().any(|(channel, _)| *channel != 30);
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
            payloads.map(|payload| (*channel, &payload[..]))
        });
        let messages: Vec<(u8, &[u8])> = messages.collect();
        let mut builder = Builder::default();
        // What an earlier bundle has left behind must not matter.
        builder.build(&[(9, &[1; 99])], zstd);
        builder.build(&messages, zstd).map(<[u8]>::to_vec)
    }

    const ZSTD: Zstd = Zstd {
        enabled: true,
        deltas: false,
        level: -2,
    };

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
