//! Port of C# `BasisPeerIdAllocator`: ids are handed out lowest first and reused, oldest release
//! first, once they have been free for five seconds. Reuse keeps ids small, and small ids fit the
//! one-byte form of voice and avatar messages.

use basis_clock::Instant;
use std::collections::VecDeque;
use std::time::Duration;

pub const REUSE_DELAY: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct PeerIds {
    /// Ids that were released, with the time from which they may be used again.
    released: VecDeque<(Instant, u16)>,
    next: u32,
}

impl PeerIds {
    /// `None` when all 65536 ids are in use.
    pub fn allocate(&mut self, now: Instant) -> Option<u16> {
        let ready = self.released.front().is_some_and(|(at, _)| *at <= now);
        if !ready {
            if let Ok(id) = u16::try_from(self.next) {
                self.next += 1;
                return Some(id);
            }
        }
        self.released.pop_front().map(|(_, id)| id)
    }

    /// `id` must come from [`PeerIds::allocate`] and be released once.
    pub fn release(&mut self, id: u16, now: Instant) {
        self.released.push_back((now + REUSE_DELAY, id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn released_ids_come_back_after_the_delay_oldest_first() {
        let start = Instant::now();
        let mut ids = PeerIds::default();
        for expected in 0..3 {
            assert_eq!(ids.allocate(start), Some(expected));
        }
        ids.release(1, start);
        ids.release(0, start);
        assert_eq!(ids.allocate(start), Some(3));
        let later = start + REUSE_DELAY;
        assert_eq!(ids.allocate(later), Some(1));
        assert_eq!(ids.allocate(later), Some(0));
        assert_eq!(ids.allocate(later), Some(4));
    }

    #[test]
    fn an_exhausted_range_reuses_early_and_then_refuses() {
        let start = Instant::now();
        let mut ids = PeerIds::default();
        for expected in 0..=u16::MAX {
            assert_eq!(ids.allocate(start), Some(expected));
        }
        assert_eq!(ids.allocate(start), None);
        ids.release(7, start);
        assert_eq!(ids.allocate(start), Some(7));
        assert_eq!(ids.allocate(start), None);
    }

    #[test]
    fn no_id_is_ever_held_twice() {
        let mut now = Instant::now();
        let mut ids = PeerIds::default();
        let mut held: Vec<u16> = Vec::new();
        let mut seed = 0x9E37_79B9u32;
        for _ in 0..100_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            now += Duration::from_millis(u64::from(seed % 200));
            if seed & 0x100 == 0 && !held.is_empty() {
                let id = held.swap_remove(seed as usize % held.len());
                ids.release(id, now);
            } else {
                held.push(ids.allocate(now).unwrap());
            }
        }
        assert_eq!(held.iter().collect::<HashSet<_>>().len(), held.len());
        assert!(ids.next < 2_000, "ids are not reused: {}", ids.next);
    }
}
