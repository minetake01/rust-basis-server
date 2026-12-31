//! The clips the server keeps, and what the messages about them look like.

use super::*;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub(super) const OFFER: u8 = 1;
pub(super) const CHUNK: u8 = 2;
pub(super) const REMOVE: u8 = 3;
pub(super) const POSE: u8 = 4;
pub(super) const NEED: u8 = 5;
pub(super) const CACHE_STATE: u8 = 6;
pub(super) const CACHE_OFFER: u8 = 7;
pub(super) const CACHE_REQUEST: u8 = 8;
pub(super) const CACHE_CATALOG: u8 = 9;
pub(super) const HANDOVER: u8 = 10;
pub(super) const PERSISTENCE: u8 = 11;

pub(super) const NOT_HELD: u8 = 0;
pub(super) const UPLOAD: u8 = 1;
pub(super) const HELD: u8 = 2;

pub(super) const HEADER: usize = 17;
pub(super) const CHUNK_HEADER: usize = HEADER + 4;
pub(super) const CHUNK_BYTES: usize = 16 * 1024;
pub(super) const POSE_BYTES: usize = 32;
/// [header][size:4][kind][flags][pose][name length:2][name]
pub(super) const POSE_AT: usize = HEADER + 6;
pub(super) const NAME_AT: usize = POSE_AT + POSE_BYTES + 2;
pub(super) const MAX_NAME: usize = 160;
pub(super) const FLAG_PROTECTED: u8 = 1;
pub(super) const KNOWN_FLAGS: u8 = 3;
pub(super) const MAX_CLIP: i64 = 1024 * 1024 * 1024;
pub(super) const MAX_NEEDED: usize = 512;
pub(super) const MAX_QUEUED: usize = 256;
pub(super) const MEGABYTE: i64 = 1024 * 1024;

pub(super) type Id = [u8; 16];

pub(super) struct Clip {
    pub(super) owner: u16,
    pub(super) sequence: u64,
    pub(super) bytes: usize,
    pub(super) protected: bool,
    pub(super) offer: Vec<u8>,
    pub(super) held: Vec<bool>,
    pub(super) file: File,
    pub(super) path: PathBuf,
}

impl Clip {
    pub(super) fn is_complete(&self) -> bool {
        self.held.iter().all(|held| *held)
    }

    pub(super) fn chunk_length(&self, index: usize) -> usize {
        self.bytes
            .saturating_sub(index * CHUNK_BYTES)
            .min(CHUNK_BYTES)
    }

    pub(super) fn seek(&mut self, index: usize) -> io::Result<()> {
        let at = SeekFrom::Start((index * CHUNK_BYTES) as u64);
        self.file.seek(at).map(|_| ())
    }

    /// A chunk as clients get it.
    pub(super) fn read(&mut self, id: &Id, index: usize) -> io::Result<Vec<u8>> {
        let mut message = [&[CHUNK][..], id, &(index as i32).to_le_bytes()].concat();
        message.resize(CHUNK_HEADER + self.chunk_length(index), 0);
        self.seek(index)?;
        self.file.read_exact(&mut message[CHUNK_HEADER..])?;
        Ok(message)
    }

    pub(super) fn announcement(&self) -> Vec<u8> {
        let mut offer = self.offer.clone();
        offer[0] = CACHE_OFFER;
        offer
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Chunks on their way to a player.
pub(super) struct Delivery {
    pub(super) player: u16,
    pub(super) clip: Id,
    /// The whole clip from here on, if there is any left.
    pub(super) next: usize,
    pub(super) asked: VecDeque<usize>,
}

#[derive(Default)]
pub(in crate::server) struct Clips {
    pub(super) clips: HashMap<Id, Clip>,
    pub(super) sequence: u64,
    pub(super) deliveries: VecDeque<Delivery>,
    /// Players who have asked what there is.
    pub(super) ready: HashSet<u16>,
    pub(super) folder: Option<PathBuf>,
    pub(super) allowance: Option<Bucket>,
}

impl Clips {
    /// Our own folder, after removing those of servers that no longer run.
    pub(super) fn folder(&mut self, configured: &str) -> io::Result<PathBuf> {
        if let Some(folder) = self.folder.as_ref().filter(|folder| folder.is_dir()) {
            return Ok(folder.clone());
        }
        let root = match configured.trim() {
            "" => std::env::temp_dir().join("BasisClipCache"),
            root => PathBuf::from(root),
        };
        std::fs::create_dir_all(&root)?;
        let own = std::process::id();
        for entry in std::fs::read_dir(&root)?.flatten() {
            let name = entry.file_name();
            let owner = name.to_str().and_then(|name| name.parse::<u32>().ok());
            if owner.is_some_and(|owner| owner != own && !basis_process::is_running(owner)) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        let mut folder = root.join(own.to_string());
        // Several servers in one process only happen in tests. One must not remove the folder just
        // when another is about to use it.
        if cfg!(test) {
            folder.push(rand::random::<u64>().to_string());
        }
        std::fs::create_dir_all(&folder)?;
        self.folder = Some(folder.clone());
        Ok(folder)
    }

    pub(super) fn bytes(&self) -> i64 {
        self.clips.values().map(|clip| clip.bytes as i64).sum()
    }

    /// The oldest clip of whoever takes most room.
    pub(super) fn victim(&self) -> Option<Id> {
        let mut used: HashMap<u16, usize> = HashMap::new();
        for clip in self.clips.values() {
            *used.entry(clip.owner).or_default() += clip.bytes;
        }
        let (heaviest, _) = used.into_iter().max_by_key(|(_, bytes)| *bytes)?;
        let own = self.clips.iter().filter(|(_, c)| c.owner == heaviest);
        own.min_by_key(|(_, clip)| clip.sequence).map(|(id, _)| *id)
    }

    pub(super) fn delivery(&mut self, player: u16, clip: Id) -> &mut Delivery {
        let known = self.deliveries.iter();
        let known = known
            .into_iter()
            .position(|d| d.player == player && d.clip == clip);
        let index = known.unwrap_or_else(|| {
            self.deliveries.push_back(Delivery {
                player,
                clip,
                next: usize::MAX,
                asked: VecDeque::new(),
            });
            self.deliveries.len() - 1
        });
        &mut self.deliveries[index]
    }
}

impl Drop for Clips {
    fn drop(&mut self) {
        self.clips.clear();
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir(folder);
        }
    }
}
