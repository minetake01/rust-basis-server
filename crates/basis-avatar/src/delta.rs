//! Port of C# `BasisAvatarDeltaCompression`. A delta names the fields of a pose that changed since
//! a keyframe and holds, for each channel of those fields, either its new value or its difference
//! to the keyframe, whichever is shorter for the field.

use crate::repack::{payload_bytes, read_bits, rotation_bytes, rotation_channels, POSITION_BYTES};
use basis_protocol::AvatarQuality;
use std::sync::OnceLock;

/// Position, 31 rotation fields, scale, body rotation, hips offset, hips rotation, end effectors.
const FIELD_COUNT: usize = 37;
const MASK_BYTES: usize = FIELD_COUNT.div_ceil(8);

#[derive(Clone, Copy)]
pub(crate) struct Channel {
    pub offset: usize,
    pub width: usize,
    /// Always sent as its value, never as a difference.
    pub raw: bool,
}

/// `widths` packed one after the other from bit `offset`; the flag marks raw channels.
pub(crate) fn channels(mut offset: usize, widths: &[(usize, bool)]) -> Vec<Channel> {
    let channel = |&(width, raw): &(usize, bool)| {
        let channel = Channel { offset, width, raw };
        offset += width;
        channel
    };
    widths.iter().map(channel).collect()
}

fn fields(quality: AvatarQuality) -> &'static [Vec<Channel>] {
    static FIELDS: OnceLock<[Vec<Vec<Channel>>; 4]> = OnceLock::new();
    let all = FIELDS.get_or_init(|| {
        [
            AvatarQuality::VeryLow,
            AvatarQuality::Low,
            AvatarQuality::Medium,
            AvatarQuality::High,
        ]
        .map(build_fields)
    });
    &all[quality as usize]
}

fn build_fields(quality: AvatarQuality) -> Vec<Vec<Channel>> {
    const DELTA: bool = false;
    const RAW: bool = true;
    let quaternion = vec![(8, RAW), (16, DELTA), (16, DELTA), (16, DELTA)];
    let effectors = if quality == AvatarQuality::High {
        let effector = [&[(12, DELTA); 3][..], &[(2, RAW)], &[(10, DELTA); 3]].concat();
        [vec![(8, RAW)], effector.repeat(4)].concat()
    } else {
        Vec::new()
    };
    let mut fields = vec![channels(0, &[(24, DELTA); 3])];
    fields.extend(rotation_channels(quality));
    let mut at = (POSITION_BYTES + rotation_bytes(quality)) * 8;
    for widths in [
        vec![(16, RAW)],
        quaternion.clone(),
        vec![(13, DELTA), (13, DELTA), (13, DELTA), (1, RAW)],
        quaternion,
        effectors,
    ] {
        fields.push(channels(at, &widths));
        at += widths.iter().map(|(width, _)| width).sum::<usize>();
    }
    assert_eq!(
        (fields.len(), at),
        (FIELD_COUNT, payload_bytes(quality) * 8)
    );
    fields
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = self.data.get(self.at / 8)?;
        let bit = byte >> (self.at % 8) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    /// Up to 32 bits.
    fn value(&mut self, width: usize) -> Option<u32> {
        let end = self.at + width;
        if end > self.data.len() * 8 {
            return None;
        }
        let value = read_bits(self.data, self.at, width);
        self.at = end;
        Some(value as u32)
    }

    /// A zigzag-coded number in Exp-Golomb form.
    fn difference(&mut self) -> Option<i32> {
        let left = self.data.len() * 8 - self.at;
        let zeros = match left {
            0 => return None,
            left => read_bits(self.data, self.at, left.min(33)).trailing_zeros() as usize,
        };
        // The digits that follow as many zeros, and a one in front of them.
        if zeros > 32 || 2 * zeros + 1 > left {
            return None;
        }
        self.at += zeros + 1;
        let digits = read_bits(self.data, self.at, zeros);
        self.at += zeros;
        let digits = digits.reverse_bits().checked_shr(64 - zeros as u32);
        let number = (1u64 << zeros | digits.unwrap_or(0)) as u32;
        let zigzag = number.wrapping_sub(1);
        Some((zigzag >> 1) as i32 ^ -((zigzag & 1) as i32))
    }
}

fn read(payload: &[u8], channel: &Channel) -> Option<u32> {
    let mut bits = Bits {
        data: payload,
        at: channel.offset,
    };
    bits.value(channel.width)
}

/// The pose `delta` describes relative to `keyframe`, and how many bytes the delta takes up.
pub fn apply(keyframe: &[u8], delta: &[u8], quality: AvatarQuality) -> Option<(Vec<u8>, usize)> {
    let mask = delta.get(..MASK_BYTES)?;
    let mut pose = keyframe.get(..payload_bytes(quality))?.to_vec();
    let mut bits = Bits {
        data: delta,
        at: MASK_BYTES * 8,
    };
    for (index, field) in fields(quality).iter().enumerate() {
        if mask[index / 8] >> (index % 8) & 1 == 0 {
            continue;
        }
        let whole = bits.bit()? == 1;
        for channel in field {
            let value = if whole || channel.raw {
                bits.value(channel.width)?
            } else {
                let known = read(keyframe, channel)?;
                known.wrapping_add_signed(bits.difference()?)
            };
            let shift = channel.offset % 8;
            let mask = ((1u64 << channel.width) - 1) << shift;
            let bits = u64::from(value) << shift & mask;
            let (mask, bits) = (mask.to_le_bytes(), bits.to_le_bytes());
            let place = pose[channel.offset / 8..].iter_mut();
            for (byte, (mask, bits)) in place.zip(mask.into_iter().zip(bits)) {
                *byte = *byte & !mask | bits;
            }
        }
    }
    Some((pose, bits.at.div_ceil(8)))
}

struct BitWriter {
    data: Vec<u8>,
    at: usize,
}

impl BitWriter {
    /// The lowest `width` bits, up to 57.
    fn put(&mut self, value: u64, width: usize) {
        let value = value & ((1 << width) - 1);
        let (first, shift) = (self.at / 8, self.at % 8);
        self.at += width;
        self.data.resize(self.at.div_ceil(8), 0);
        let bits = (value << shift).to_le_bytes();
        for (byte, bits) in self.data[first..].iter_mut().zip(bits) {
            *byte |= bits;
        }
    }
}

/// `current` as a delta to `keyframe`; `None` if either has the wrong length.
pub fn build(keyframe: &[u8], current: &[u8], quality: AvatarQuality) -> Option<Vec<u8>> {
    let size = payload_bytes(quality);
    if keyframe.len() != size || current.len() != size {
        return None;
    }
    let mut mask = [0u8; MASK_BYTES];
    let mut body = BitWriter {
        data: Vec::with_capacity(size),
        at: 0,
    };
    let mut values: Vec<(&Channel, u32, u32)> = Vec::new();
    for (index, field) in fields(quality).iter().enumerate() {
        values.clear();
        values.extend(field.iter().filter_map(|channel| {
            Some((channel, read(current, channel)?, read(keyframe, channel)?))
        }));
        if values.iter().all(|(_, now, before)| now == before) {
            continue;
        }
        mask[index / 8] |= 1 << (index % 8);
        // The number that stands for the difference, wrapped into the width of the channel.
        let number = |channel: &Channel, now: u32, before: u32| {
            let shift = 32 - channel.width;
            let difference = (now.wrapping_sub(before) << shift) as i32 >> shift;
            ((difference << 1) ^ (difference >> 31)) as u32 + 1
        };
        let length = |&(channel, now, before): &(&Channel, u32, u32)| {
            if channel.raw {
                return channel.width;
            }
            2 * number(channel, now, before).ilog2() as usize + 1
        };
        let plain: usize = field.iter().map(|channel| channel.width).sum();
        let whole = plain < values.iter().map(length).sum();
        body.put(u64::from(whole), 1);
        for &(channel, now, before) in &values {
            if whole || channel.raw {
                body.put(u64::from(now), channel.width);
                continue;
            }
            // As many zeros as digits follow the first one, then the number from its highest digit on.
            let number = number(channel, now, before);
            let digits = number.ilog2();
            let reversed = number.reverse_bits() >> (31 - digits);
            body.put(u64::from(reversed) << digits, 2 * digits as usize + 1);
        }
    }
    Some([&mask[..], &body.data].concat())
}

#[cfg(test)]
mod tests {
    use super::*;
    use AvatarQuality::{High, Low, Medium, VeryLow};

    #[test]
    fn a_delta_without_changes_is_the_keyframe() {
        let keyframe: Vec<u8> = (0..159u8).collect();
        let mut delta = build(&keyframe, &keyframe, High).unwrap();
        assert_eq!(delta, [0; MASK_BYTES]);
        delta.push(9);
        let rest_is_not_its_own = apply(&keyframe, &delta, High);
        assert_eq!(rest_is_not_its_own, Some((keyframe, 5)));
    }

    #[test]
    fn every_pose_survives_at_every_quality() {
        let mut seed = 0x9E37_79B9u32;
        for round in 0..2000 {
            for quality in [VeryLow, Low, Medium, High] {
                let mut next = |changes: u32| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed.is_multiple_of(changes).then_some(seed as u8)
                };
                let size = payload_bytes(quality);
                let keyframe: Vec<u8> = (0..size).map(|_| next(1).unwrap()).collect();
                let change = 1 + round % 40;
                let current: Vec<u8> = keyframe
                    .iter()
                    .map(|byte| next(change).unwrap_or(*byte))
                    .collect();
                let delta = build(&keyframe, &current, quality).unwrap();
                let length = delta.len();
                assert_eq!(apply(&keyframe, &delta, quality), Some((current, length)));
                assert_eq!(apply(&keyframe, &delta[..length - 1], quality), None);
            }
        }
    }

    #[test]
    fn small_movements_take_few_bytes() {
        let keyframe = vec![0; 159];
        let mut moved = keyframe.clone();
        moved[0] = 1;
        // Mode, 011 for x + 1, and one bit each for y and z.
        let delta = [1, 0, 0, 0, 0, 0b11_1100];
        assert_eq!(build(&keyframe, &moved, High).unwrap(), delta);
        assert_eq!(apply(&keyframe[1..], &delta, High), None);
        assert_eq!(apply(&keyframe, &[0xFF; 5], High), None);
    }
}
