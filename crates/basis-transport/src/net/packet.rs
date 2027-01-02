//! What LiteNetLib's packets look like.

use super::connect_guard::COOKIE_BYTES;
use super::path_mtu;

pub const UNRELIABLE: u8 = 0;
pub const CHANNELED: u8 = 1;
pub const ACK: u8 = 2;
pub const PING: u8 = 3;
pub const PONG: u8 = 4;
pub const CONNECT_REQUEST: u8 = 5;
pub const CONNECT_ACCEPT: u8 = 6;
pub const DISCONNECT: u8 = 7;
pub const UNCONNECTED: u8 = 8;
pub const MTU_CHECK: u8 = 9;
pub const MTU_OK: u8 = 10;
pub const MERGED: u8 = 12;
pub const SHUTDOWN_OK: u8 = 13;
pub const PEER_NOT_FOUND: u8 = 14;
pub const INVALID_PROTOCOL: u8 = 15;
pub const NAT_MESSAGE: u8 = 16;
pub const EMPTY: u8 = 17;
pub const COMPACT_MERGED: u8 = 18;
pub const CONNECT_COOKIE: u8 = 19;

pub const PROTOCOL_ID: i32 = 14;
pub const CHANNELED_HEADER: usize = 4;
pub const UNRELIABLE_HEADER: usize = 2;
pub const FRAGMENT_HEADER: usize = 6;
/// In the first byte of a packet that is part of a message.
pub const FRAGMENTED: u8 = 0x80;

/// The kind of a packet: the lower bits of its first byte.
pub fn kind(data: &[u8]) -> Option<u8> {
    data.first().map(|first| first & 0x1F)
}

/// The number that tells a connection from an earlier one of the same address.
pub fn connection_number(data: &[u8]) -> u8 {
    data[0] >> 5 & 3
}

/// The first byte of a packet.
pub fn head(kind: u8, connection_number: u8) -> u8 {
    kind | connection_number << 5
}

/// `NetPacket.Verify`: a known kind of packet, long enough to be one.
pub fn is_well_formed(data: &[u8]) -> bool {
    let Some(kind) = kind(data) else {
        return false;
    };
    let header = match kind {
        UNRELIABLE => UNRELIABLE_HEADER,
        CHANNELED | ACK => CHANNELED_HEADER,
        PING => 3,
        PONG => 11,
        CONNECT_REQUEST => 18,
        CONNECT_ACCEPT => 15,
        DISCONNECT => 9,
        CONNECT_COOKIE => 9 + COOKIE_BYTES,
        kind if kind > CONNECT_COOKIE => return false,
        _ => 1,
    };
    let fragment = if data[0] & FRAGMENTED == 0 {
        0
    } else {
        FRAGMENT_HEADER
    };
    data.len() >= header + fragment
}

/// Size of a probe, which it states at both ends, if it arrived whole.
pub fn probe_size(data: &[u8]) -> Option<usize> {
    let size = (data.len() as u32).to_le_bytes();
    let whole = (path_mtu::SMALLEST..=path_mtu::LARGEST).contains(&data.len())
        && data[1..5] == size
        && data.ends_with(&size);
    whole.then_some(data.len())
}

/// What a packet of a connection consists of.
#[derive(Debug, PartialEq, Eq)]
pub enum Part<'a> {
    /// Unreliable, acknowledged or an acknowledgement.
    Packet(&'a [u8]),
    /// An unreliable message without a header of its own: channel and content.
    Message(u8, &'a [u8]),
}

/// The packets in a merged one: `[length:2][packet]...`.
pub fn split_merged(data: &[u8]) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut rest = &data[1..];
    while let Some((length, after)) = rest.split_first_chunk() {
        let length = usize::from(u16::from_le_bytes(*length));
        if length == 0 || length > after.len() {
            break;
        }
        let (part, after) = after.split_at(length);
        parts.push(Part::Packet(part));
        rest = after;
    }
    parts
}

/// In a tag: what follows is a packet with its header, not a message.
pub const WHOLE_PACKET: u8 = 0x40;
/// In a tag: the length has two bytes.
pub const LONG: u8 = 0x80;

/// Like [`split_merged`], where unreliable messages leave out their header:
/// `[tag][length:1 or 2][content]...`. The tag is a channel and two flags.
pub fn split_compact(data: &[u8]) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut rest = &data[1..];
    while let [tag, after @ ..] = rest {
        let (length, after) = match after {
            [low, high, after @ ..] if tag & LONG != 0 => {
                (u16::from_le_bytes([*low, *high]), after)
            }
            [length, after @ ..] if tag & LONG == 0 => (u16::from(*length), after),
            _ => break,
        };
        let Some((part, after)) = after.split_at_checked(usize::from(length)) else {
            break;
        };
        parts.push(if tag & WHOLE_PACKET != 0 {
            Part::Packet(part)
        } else {
            Part::Message(tag & 0x3F, part)
        });
        rest = after;
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_packets_come_apart_until_one_is_cut_short() {
        let whole = [MERGED, 2, 0, 7, 8, 1, 0, 9, 3, 0, 1];
        let parts = [Part::Packet(&[7, 8][..]), Part::Packet(&[9])];
        assert_eq!(split_merged(&whole), parts);
        assert!(split_merged(&[MERGED, 0, 0, 1, 0, 9]).is_empty());
        assert!(split_merged(&[MERGED]).is_empty());
    }

    #[test]
    fn compact_ones_are_messages_or_packets() {
        let whole = [
            COMPACT_MERGED,
            3,
            1,
            7,
            0x40,
            2,
            8,
            9,
            0x85,
            1,
            0,
            6,
            4,
            0,
            5,
            2,
            1,
        ];
        let parts = [
            Part::Message(3, &[7][..]),
            Part::Packet(&[8, 9]),
            Part::Message(5, &[6]),
            Part::Message(4, &[]),
        ];
        assert_eq!(split_compact(&whole), parts);
        for cut in [
            &[COMPACT_MERGED][..],
            &[COMPACT_MERGED, 3],
            &[COMPACT_MERGED, 0x83, 1],
        ] {
            assert!(split_compact(cut).is_empty());
        }
    }
}
