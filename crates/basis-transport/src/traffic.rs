//! Messages and bytes per channel while an admin watches them: C# `BasisNetworkStatistics`.

use basis_wire::Writer;

/// Messages and bytes.
type Counts = [(u64, u64); 256];

pub struct Traffic {
    pub recording: bool,
    received: Counts,
    sent: Counts,
}

impl Default for Traffic {
    fn default() -> Self {
        Self {
            recording: false,
            received: [(0, 0); 256],
            sent: [(0, 0); 256],
        }
    }
}

impl Traffic {
    pub fn receive(&mut self, channel: u8, bytes: usize) {
        if self.recording {
            count(&mut self.received, channel, bytes);
        }
    }

    pub fn send(&mut self, channel: u8, bytes: usize) {
        if self.recording {
            count(&mut self.sent, channel, bytes);
        }
    }

    /// What was counted since the last call, as clients read it: Brotli around
    /// `[channels][channel, messages, bytes]...` for both directions.
    pub fn take(&mut self) -> Vec<u8> {
        let mut raw = Vec::new();
        for counts in [&mut self.received, &mut self.sent] {
            let used = counts.iter().filter(|(messages, _)| *messages > 0).count();
            put_varint(&mut raw, used as u64);
            for (channel, (messages, bytes)) in counts.iter_mut().enumerate() {
                if *messages > 0 {
                    raw.push(channel as u8);
                    put_varint(&mut raw, std::mem::take(messages));
                    put_varint(&mut raw, std::mem::take(bytes));
                }
            }
        }
        store_as_brotli(&raw)
    }
}

fn count(counts: &mut Counts, channel: u8, bytes: usize) {
    let (messages, total) = &mut counts[usize::from(channel)];
    *messages += 1;
    *total += bytes as u64;
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// A Brotli stream that holds `raw` as it is. A few hundred bytes of numbers would hardly shrink.
/// `raw` must be 1 to 65536 bytes long.
fn store_as_brotli(raw: &[u8]) -> Vec<u8> {
    let mut w = Writer::with_capacity(raw.len() + 4);
    // From the lowest bit: window of 64 KB (0), not the last block (0), four digits of length
    // (00), length - 1 (16 bits), uncompressed (1).
    let header = (raw.len() as u32 - 1) << 4 | 1 << 20;
    w.put_bytes(&header.to_le_bytes()[..3]);
    w.put_bytes(raw);
    // The last block, empty.
    w.put_u8(3);
    w.into_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_reported_once_and_only_while_recording() {
        let mut traffic = Traffic::default();
        traffic.receive(3, 9);
        assert_eq!(traffic.take()[3..], [0, 0, 3]);
        traffic.recording = true;
        traffic.receive(3, 200);
        traffic.receive(3, 100);
        traffic.send(61, 5);
        let raw = [1, 3, 2, 0xAC, 0x02, 1, 61, 1, 5];
        let taken = traffic.take();
        // Length 9: 8 << 4 | 1 << 20.
        assert_eq!(taken, [&[0x80, 0, 0x10][..], &raw, &[3]].concat());
        assert_eq!(traffic.take()[3..], [0, 0, 3]);
    }
}
