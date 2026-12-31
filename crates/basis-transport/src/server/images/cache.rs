//! The pictures the server keeps, and what the messages about them look like.

use super::*;
use std::collections::{BTreeMap, VecDeque};

pub(super) const SPAWN: u8 = 1;
pub(super) const CHUNK: u8 = 2;
pub(super) const TRANSFORM: u8 = 3;
pub(super) const DESPAWN: u8 = 4;
pub(super) const ANIMATION_SPAWN: u8 = 6;
pub(super) const ANIMATION_CHUNK: u8 = 7;
pub(super) const CACHE_STATE: u8 = 8;
pub(super) const CACHE_OFFER: u8 = 9;
pub(super) const CACHE_REQUEST: u8 = 10;
pub(super) const HANDOVER: u8 = 11;
pub(super) const PERSISTENCE: u8 = 12;

/// Operation and id, in front of every message.
pub(super) const HEADER: usize = 17;
/// Position and rotation.
pub(super) const POSE: usize = 28;
pub(super) const MAX_NAME: usize = 1024;
/// What C# counts for the place a chunk takes, on top of its bytes.
pub(super) const SLOT: i64 = 8;
pub(super) const MAX_QUEUED: usize = 256;
pub(super) type Id = [u8; 16];

/// A header and the chunks that belong to it.
pub(super) struct Pieces {
    pub(super) header: Vec<u8>,
    pub(super) chunks: BTreeMap<u32, Vec<u8>>,
    pub(super) total: u32,
}

impl Pieces {
    pub(super) fn is_complete(&self) -> bool {
        self.chunks.len() == self.total as usize
    }
}

pub(super) struct Image {
    pub(super) owner: u16,
    pub(super) sequence: u64,
    pub(super) still: Pieces,
    /// Where the pose is in the header.
    pub(super) pose_at: usize,
    /// The last message that moved the picture.
    pub(super) moved: Option<Vec<u8>>,
    pub(super) animation: Option<Pieces>,
    pub(super) bytes: i64,
    /// Who knows about it, has it, and has its animation.
    pub(super) offered: HashSet<u16>,
    pub(super) delivered: HashSet<u16>,
    pub(super) animated: HashSet<u16>,
}

impl Image {
    /// The header, with the picture where it is now.
    pub(super) fn spawn(&self) -> Vec<u8> {
        let mut spawn = self.still.header.clone();
        if let Some(moved) = &self.moved {
            spawn[self.pose_at..self.pose_at + POSE].copy_from_slice(&moved[HEADER..HEADER + POSE]);
        }
        spawn
    }

    pub(super) fn offer(&self) -> Vec<u8> {
        let mut offer = self.spawn();
        offer[0] = CACHE_OFFER;
        offer
    }

    pub(super) fn is_animated(&self) -> bool {
        self.animation.as_ref().is_some_and(Pieces::is_complete)
    }

    pub(super) fn animation_messages(&self) -> impl Iterator<Item = (u16, Vec<u8>)> + '_ {
        let pieces = self.animation.iter();
        let messages =
            pieces.flat_map(|p| std::iter::once(&p.header).chain(p.chunks.values()).cloned());
        messages.map(|message| (self.owner, message))
    }
}

/// Messages on their way to a player who asked for pictures, and what they may still use.
pub(super) struct Replay {
    pub(super) messages: VecDeque<(u16, Vec<u8>)>,
    pub(super) allowance: Bucket,
}

#[derive(Default)]
pub(in crate::server) struct Images {
    pub(super) images: HashMap<Id, Image>,
    pub(super) sequence: u64,
    pub(super) replays: HashMap<u16, Replay>,
}

impl Images {
    /// What has to go before `owner` may store `cost` more; `None` if it cannot fit. Everybody has
    /// an equal share, and who is over it only pushes out their own pictures.
    pub(super) fn make_room(
        &self,
        owner: u16,
        cost: i64,
        except: &Id,
        c: &ServerConfig,
    ) -> Option<Vec<Id>> {
        const MEGABYTE: i64 = 1024 * 1024;
        let cap = i64::from(c.image_cache_max_megabytes.max(0)) * MEGABYTE;
        if cost > cap {
            return None;
        }
        let owners: HashSet<u16> = self.images.values().map(|image| image.owner).collect();
        let owners = owners.len() + usize::from(!owners.contains(&owner));
        let side = i64::from(c.image_max_resolution_k) * 1024;
        let least = match i64::from(c.image_cache_min_owner_megabytes) {
            least @ 1.. => (least * MEGABYTE).max(side * side * 2),
            _ => 0,
        };
        let share = (cap / owners as i64).max(least.min(cap));
        if cost > share {
            return None;
        }
        let mut gone: Vec<Id> = Vec::new();
        let mut held: HashMap<u16, Vec<(u64, Id, i64)>> = HashMap::new();
        for (id, image) in &self.images {
            let own = held.entry(image.owner).or_default();
            own.push((image.sequence, *id, image.bytes));
        }
        let mut total: i64 = self.images.values().map(|image| image.bytes).sum();
        let sum = |list: &[(u64, Id, i64)]| list.iter().map(|(_, _, bytes)| bytes).sum::<i64>();
        for list in held.values_mut() {
            list.sort_unstable();
        }
        loop {
            let own = held.get(&owner).map_or(0, |list| sum(list));
            let from = if own + cost > share {
                owner
            } else if total + cost > cap {
                *held.iter().max_by_key(|(_, list)| sum(list))?.0
            } else {
                return Some(gone);
            };
            let list = held.get_mut(&from)?;
            let index = list.iter().position(|(_, id, _)| id != except)?;
            let (_, id, bytes) = list.remove(index);
            gone.push(id);
            total -= bytes;
        }
    }
}

/// How many chunks a header announces, and where its pose is.
pub(super) fn read_spawn(payload: &[u8]) -> Option<(u32, usize)> {
    let mut r = Reader::new(payload);
    r.get_bytes(HEADER + 2).ok()?;
    let mut length = 0usize;
    for shift in (0..35).step_by(7) {
        let byte = r.get_u8().ok()?;
        length |= usize::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        if shift == 28 {
            return None;
        }
    }
    r.get_bytes(Some(length).filter(|length| *length <= MAX_NAME)?)
        .ok()?;
    // Width, height and size of the file.
    r.get_bytes(12).ok()?;
    let total = u32::try_from(r.get_i32().ok()?).ok()?;
    let pose_at = r.position();
    (total > 0 && r.remaining() >= POSE).then_some((total, pose_at))
}

pub(super) fn is_animation(payload: &[u8]) -> bool {
    matches!(payload.first(), Some(&(ANIMATION_SPAWN | ANIMATION_CHUNK)))
}
