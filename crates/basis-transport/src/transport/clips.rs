//! Shared video clips, kept in files so their sharer uploads them once: a port of C#
//! `BasisNetworkClipCache`.

use super::*;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

pub(super) const SHARE_ID: &str = "BasisMediaClipShare";

const OFFER: u8 = 1;
const CHUNK: u8 = 2;
const REMOVE: u8 = 3;
const POSE: u8 = 4;
const NEED: u8 = 5;
const CACHE_STATE: u8 = 6;
const CACHE_OFFER: u8 = 7;
const CACHE_REQUEST: u8 = 8;
const CACHE_CATALOG: u8 = 9;
const HANDOVER: u8 = 10;
const PERSISTENCE: u8 = 11;

const NOT_HELD: u8 = 0;
const UPLOAD: u8 = 1;
const HELD: u8 = 2;

const HEADER: usize = 17;
const CHUNK_HEADER: usize = HEADER + 4;
const CHUNK_BYTES: usize = 16 * 1024;
const POSE_BYTES: usize = 32;
/// [header][size:4][kind][flags][pose][name length:2][name]
const POSE_AT: usize = HEADER + 6;
const NAME_AT: usize = POSE_AT + POSE_BYTES + 2;
const MAX_NAME: usize = 160;
const FLAG_PROTECTED: u8 = 1;
const KNOWN_FLAGS: u8 = 3;
const MAX_CLIP: i64 = 1024 * 1024 * 1024;
const MAX_NEEDED: usize = 512;
const MAX_QUEUED: usize = 256;
const MEGABYTE: i64 = 1024 * 1024;

type Id = [u8; 16];

struct Clip {
    owner: u16,
    sequence: u64,
    bytes: usize,
    protected: bool,
    offer: Vec<u8>,
    held: Vec<bool>,
    file: File,
    path: PathBuf,
}

impl Clip {
    fn is_complete(&self) -> bool {
        self.held.iter().all(|held| *held)
    }

    fn chunk_length(&self, index: usize) -> usize {
        self.bytes
            .saturating_sub(index * CHUNK_BYTES)
            .min(CHUNK_BYTES)
    }

    fn seek(&mut self, index: usize) -> io::Result<()> {
        let at = SeekFrom::Start((index * CHUNK_BYTES) as u64);
        self.file.seek(at).map(|_| ())
    }

    /// A chunk as clients get it.
    fn read(&mut self, id: &Id, index: usize) -> io::Result<Vec<u8>> {
        let mut message = [&[CHUNK][..], id, &(index as i32).to_le_bytes()].concat();
        message.resize(CHUNK_HEADER + self.chunk_length(index), 0);
        self.seek(index)?;
        self.file.read_exact(&mut message[CHUNK_HEADER..])?;
        Ok(message)
    }

    fn announcement(&self) -> Vec<u8> {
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
struct Delivery {
    player: u16,
    clip: Id,
    /// The whole clip from here on, if there is any left.
    next: usize,
    asked: VecDeque<usize>,
}

#[derive(Default)]
pub(super) struct Clips {
    clips: HashMap<Id, Clip>,
    sequence: u64,
    deliveries: VecDeque<Delivery>,
    /// Players who have asked what there is.
    ready: HashSet<u16>,
    folder: Option<PathBuf>,
    budget: Option<(f64, Instant)>,
}

impl Clips {
    /// Our own folder, after removing those of servers that no longer run.
    fn folder(&mut self, configured: &str) -> io::Result<PathBuf> {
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

    fn bytes(&self) -> i64 {
        self.clips.values().map(|clip| clip.bytes as i64).sum()
    }

    /// The oldest clip of whoever takes most room.
    fn victim(&self) -> Option<Id> {
        let mut used: HashMap<u16, usize> = HashMap::new();
        for clip in self.clips.values() {
            *used.entry(clip.owner).or_default() += clip.bytes;
        }
        let (heaviest, _) = used.into_iter().max_by_key(|(_, bytes)| *bytes)?;
        let own = self.clips.iter().filter(|(_, c)| c.owner == heaviest);
        own.min_by_key(|(_, clip)| clip.sequence).map(|(id, _)| *id)
    }

    fn delivery(&mut self, player: u16, clip: Id) -> &mut Delivery {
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

/// Whether a player sent something only to themselves, which means to the server.
pub(super) fn is_for_server(sender: u16, recipients: &[u16]) -> bool {
    !recipients.is_empty() && recipients.iter().all(|to| *to == sender)
}

impl Server {
    pub(super) fn is_blocked_clip(&self, from: SocketAddr, payload: &[u8]) -> bool {
        let is_data = matches!(payload.first(), Some(&(OFFER | CHUNK)));
        is_data && self.config.video_clips_locked && !self.may(from, admin::GLOBAL_LOCK)
    }

    fn keeps_clips(&self) -> bool {
        self.config.clip_cache_enabled && self.config.clip_cache_max_megabytes > 0
    }

    fn may_share_clips(&self, owner: u16) -> bool {
        let addr = self.player(owner);
        !self.config.video_clips_locked
            || addr.is_some_and(|addr| self.may(addr, admin::GLOBAL_LOCK))
    }

    /// Looks at a message about clips that is being passed on.
    pub(super) fn observe_clip(&mut self, from: SocketAddr, payload: &[u8], for_server: bool) {
        let sender = self.peers[&from].id;
        let Some((header, body)) = payload.split_at_checked(HEADER) else {
            return;
        };
        let mut id = Id::default();
        id.copy_from_slice(&header[1..]);
        match header[0] {
            OFFER => self.store_clip(sender, id, payload),
            CHUNK => self.store_clip_chunk(sender, id, body),
            POSE if body.len() == POSE_BYTES => {
                if let Some(clip) = self.clips.clips.get_mut(&id) {
                    clip.offer[POSE_AT..POSE_AT + POSE_BYTES].copy_from_slice(body);
                }
            }
            REMOVE => {
                let locked = self.config.content_removal_locked;
                let clip = self.clips.clips.get(&id);
                if clip.is_some_and(|c| c.owner == sender || !c.protected && !locked) {
                    self.drop_clip(&id, false);
                }
            }
            NEED if for_server => self.serve_chunks(sender, id, body),
            CACHE_REQUEST if for_server && self.keeps_clips() => {
                let clip = self.clips.clips.get(&id);
                let clip = clip.filter(|clip| clip.is_complete() && clip.owner != sender);
                let Some((owner, chunks)) = clip.map(|clip| (clip.owner, clip.held.len())) else {
                    return;
                };
                if self.may_share_clips(owner) {
                    let delivery = self.clips.delivery(sender, id);
                    if delivery.next >= chunks {
                        delivery.next = 0;
                    }
                }
            }
            CACHE_CATALOG if for_server => {
                self.clips.ready.insert(sender);
                let clips = self.clips.clips.iter();
                let mut known: Vec<(u64, Id)> = clips.map(|(id, c)| (c.sequence, *id)).collect();
                known.sort_unstable();
                for (_, id) in known {
                    self.offer_clip(&id, &[sender]);
                }
            }
            PERSISTENCE if for_server => {
                if let Some(keep) = body.first() {
                    self.set_media_persistence(from, *keep != 0);
                }
            }
            _ => {}
        }
    }

    fn store_clip(&mut self, owner: u16, id: Id, payload: &[u8]) {
        if !self.keeps_clips() || payload.len() < NAME_AT || self.clips.clips.contains_key(&id) {
            return;
        }
        let number = |at: usize| i32::from_le_bytes([0, 1, 2, 3].map(|i| payload[at + i]));
        let bytes = i64::from(number(HEADER));
        let flags = payload[HEADER + 5];
        let name = usize::from(u16::from_le_bytes([
            payload[NAME_AT - 2],
            payload[NAME_AT - 1],
        ]));
        let most = (i64::from(self.config.video_clip_max_megabytes) * MEGABYTE).min(MAX_CLIP);
        if id == Id::default()
            || flags & !KNOWN_FLAGS != 0
            || name > MAX_NAME
            || NAME_AT + name != payload.len()
            || !(1..=most).contains(&bytes)
        {
            return;
        }
        let own = self.clips.clips.values().filter(|clip| clip.owner == owner);
        let cap = i64::from(self.config.clip_cache_max_megabytes) * MEGABYTE;
        if own.count() >= self.config.video_clip_max_per_player.max(1) as usize || bytes > cap {
            return;
        }
        while self.clips.bytes() + bytes > cap {
            let Some(victim) = self.clips.victim() else {
                return;
            };
            self.drop_clip(&victim, true);
        }
        let folder = self.clips.folder(&self.config.clip_cache_directory);
        let name: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let file = folder.and_then(|folder| {
            let path = folder.join(format!("{name}.clip"));
            let mut options = File::options();
            options.create(true).truncate(true).read(true).write(true);
            Ok((options.open(&path)?, path))
        });
        let (file, path) = match file {
            Ok(file) => file,
            Err(e) => {
                warn!("Clip cache could not create a file: {e}");
                return;
            }
        };
        self.clips.sequence += 1;
        let clip = Clip {
            owner,
            sequence: self.clips.sequence,
            bytes: bytes as usize,
            protected: flags & FLAG_PROTECTED != 0,
            offer: payload.to_vec(),
            held: vec![false; (bytes as usize).div_ceil(CHUNK_BYTES)],
            file,
            path,
        };
        self.clips.clips.insert(id, clip);
        self.report_clip(owner, &id, UPLOAD);
    }

    /// `[index:4][data]`
    fn store_clip_chunk(&mut self, sender: u16, id: Id, body: &[u8]) {
        let clip = self.clips.clips.get_mut(&id);
        let Some(clip) = clip.filter(|clip| clip.owner == sender) else {
            return;
        };
        let Some((index, data)) = body.split_first_chunk::<4>() else {
            return;
        };
        let index = u32::from_le_bytes(*index) as usize;
        let missing = clip.held.get(index) == Some(&false);
        if !missing || data.is_empty() || data.len() != clip.chunk_length(index) {
            return;
        }
        let written = clip.seek(index).and_then(|()| clip.file.write_all(data));
        if let Err(e) = written {
            warn!("Clip cache dropped a clip: {e}");
            self.drop_clip(&id, true);
            return;
        }
        clip.held[index] = true;
        if clip.is_complete() {
            info!(
                "Clip cache holds a clip of {} bytes from {sender}.",
                clip.bytes
            );
            self.report_clip(sender, &id, HELD);
            let ready: Vec<u16> = self.clips.ready.iter().copied().collect();
            self.offer_clip(&id, &ready);
        }
    }

    fn drop_clip(&mut self, id: &Id, tell_owner: bool) {
        let Some(clip) = self.clips.clips.remove(id) else {
            return;
        };
        self.clips.deliveries.retain(|d| d.clip != *id);
        if tell_owner {
            self.report_clip(clip.owner, id, NOT_HELD);
        }
    }

    fn report_clip(&mut self, owner: u16, id: &Id, state: u8) {
        let message = [&[CACHE_STATE][..], id, &[state]].concat();
        self.send_media(owner, SHARE_ID, owner, message);
    }

    fn offer_clip(&mut self, id: &Id, players: &[u16]) {
        let clip = self.clips.clips.get(id).filter(|clip| clip.is_complete());
        let Some((owner, offer)) = clip.map(|clip| (clip.owner, clip.announcement())) else {
            return;
        };
        if self.keeps_clips() && self.may_share_clips(owner) {
            for player in players.iter().filter(|player| **player != owner) {
                self.send_media(*player, SHARE_ID, owner, offer.clone());
            }
        }
    }

    /// `[count:2][index:4]...`, chunks a player is missing.
    fn serve_chunks(&mut self, player: u16, id: Id, body: &[u8]) {
        let Some((count, indices)) = body.split_first_chunk::<2>() else {
            return;
        };
        let count = usize::from(u16::from_le_bytes(*count));
        let clip = self.clips.clips.get(&id);
        let Some(clip) = clip.filter(|clip| clip.owner != player) else {
            return;
        };
        let (indices, rest) = indices.as_chunks::<4>();
        let readable = count <= MAX_NEEDED && indices.len() == count && rest.is_empty();
        if !readable || !self.keeps_clips() || !self.may_share_clips(clip.owner) {
            return;
        }
        let indices = indices.iter().map(|i| u32::from_le_bytes(*i) as usize);
        let held = indices.filter(|index| clip.held.get(*index) == Some(&true));
        let (held, chunks): (Vec<usize>, usize) = (held.collect(), clip.held.len());
        if !held.is_empty() {
            let asked = &mut self.clips.delivery(player, id).asked;
            let room = chunks.saturating_sub(asked.len());
            asked.extend(held.into_iter().take(room));
        }
    }

    /// Sends chunks in turn, as fast as the setting and each connection allow.
    pub(super) fn update_clips(&mut self, now: Instant) {
        if self.clips.deliveries.is_empty() {
            self.clips.budget = None;
            return;
        }
        let rate = f64::from(self.config.clip_cache_serve_megabytes.max(0)) * MEGABYTE as f64;
        let (before, at) = self.clips.budget.unwrap_or((0.0, now));
        let gained = now.duration_since(at).as_secs_f64() * rate;
        let mut tokens = match rate {
            0.0 => f64::MAX,
            _ => (before + gained).min(rate / 4.0),
        };
        let mut idle = 0;
        while tokens > 0.0 && idle < self.clips.deliveries.len() {
            let Some(mut delivery) = self.clips.deliveries.pop_front() else {
                break;
            };
            let clip = self.clips.clips.get_mut(&delivery.clip);
            let here = self.peers.values();
            let mut here = here.filter(|peer| peer.authenticated && peer.id == delivery.player);
            let (Some(clip), Some(_)) = (clip, here.next()) else {
                continue;
            };
            let index = match delivery.asked.front() {
                Some(index) => *index,
                None if delivery.next < clip.held.len() => delivery.next,
                None => continue,
            };
            if self.media_backlog(delivery.player) >= MAX_QUEUED {
                idle += 1;
                self.clips.deliveries.push_back(delivery);
                continue;
            }
            idle = 0;
            if delivery.asked.pop_front().is_none() {
                delivery.next += 1;
            }
            let id = delivery.clip;
            let player = delivery.player;
            self.clips.deliveries.push_back(delivery);
            let Some(clip) = self.clips.clips.get_mut(&id) else {
                continue;
            };
            let owner = clip.owner;
            match clip.read(&id, index) {
                Ok(message) => {
                    tokens -= message.len() as f64;
                    self.send_media(player, SHARE_ID, owner, message);
                }
                Err(e) => {
                    warn!("Clip cache could not read a clip: {e}");
                    self.drop_clip(&id, true);
                }
            }
        }
        self.clips.budget = Some((tokens, now));
    }

    /// What a player shared goes with them, or to `heir`.
    pub(super) fn leave_clips(&mut self, player: u16, heir: Option<u16>) {
        self.clips.ready.remove(&player);
        self.clips.deliveries.retain(|d| d.player != player);
        let mut handed = Vec::new();
        for (id, clip) in &mut self.clips.clips {
            if let Some(heir) = heir.filter(|_| clip.owner == player && clip.is_complete()) {
                clip.owner = heir;
                handed.push(*id);
            }
        }
        let clips = self.clips.clips.iter();
        let own = clips.filter(|(_, clip)| clip.owner == player);
        for id in own.map(|(id, _)| *id).collect::<Vec<_>>() {
            self.drop_clip(&id, false);
        }
        self.announce_heir(SHARE_ID, HANDOVER, player, heir);
        let ready: Vec<u16> = self.clips.ready.iter().copied().collect();
        for id in handed {
            self.report_clip(heir.unwrap_or(images::NOBODY), &id, HELD);
            self.offer_clip(&id, &ready);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    const INDEX: u16 = 6;
    const BYTES: usize = CHUNK_BYTES + 10;

    /// An id nobody else uses: tests share the folder.
    fn new_id() -> Id {
        rand::random()
    }

    fn offer(id: Id, bytes: usize, flags: u8) -> Vec<u8> {
        let size = (bytes as i32).to_le_bytes();
        let pose = [1; POSE_BYTES];
        [&[OFFER][..], &id, &size, &[0, flags], &pose, &[2, 0], b"hi"].concat()
    }

    fn chunk(id: Id, index: i32) -> Vec<u8> {
        let length = if index == 0 { CHUNK_BYTES } else { 10 };
        let index = index.to_le_bytes();
        [&[CHUNK][..], &id, &index, &vec![index[0] + 1; length]].concat()
    }

    fn say(server: &mut Server, from: SocketAddr, recipients: &[u16], payload: Vec<u8>) {
        let scene = SceneData {
            message_index: INDEX,
            recipients: recipients.to_vec(),
            payload,
        };
        drain_outbox(server);
        server.relay_scene(from, SCENE_CHANNEL, &scene, RELIABLE_ORDERED);
    }

    fn ops(server: &Server, to: SocketAddr) -> Vec<(u16, u8)> {
        let sent = sent_on(server, to, DIRECT_SCENE_CHANNEL).into_iter();
        sent.map(|m| (u16::from_le_bytes([m[0], m[1]]), m[4]))
            .collect()
    }

    fn room() -> (Server, SocketAddr, SocketAddr, SocketAddr) {
        let (mut server, admin, alice, bob) = server_with_players();
        server.net_ids.insert(SHARE_ID.into(), INDEX);
        (server, admin, alice, bob)
    }

    fn upload(server: &mut Server, alice: SocketAddr, id: Id) {
        say(server, alice, &[2], offer(id, BYTES, 0));
        say(server, alice, &[2], chunk(id, 1));
        say(server, alice, &[2], chunk(id, 0));
    }

    /// Every chunk `to` gets, reassembled from its fragments.
    fn chunks(server: &mut Server, to: SocketAddr) -> Vec<Vec<u8>> {
        drain_outbox(server);
        let start = Instant::now();
        for step in 0..3 {
            server.update_clips(start + Duration::from_millis(step * 100));
        }
        let mut fragments = Fragments::default();
        let sent = drain_outbox(server).into_iter().filter(|(a, _)| *a == to);
        let whole = sent.filter_map(|(_, p)| fragments.accept(&p, start));
        whole.map(|m| m[4..].to_vec()).collect()
    }

    #[test]
    fn a_clip_is_uploaded_once_and_served_to_who_asks() {
        let (mut server, _, alice, bob) = room();
        let id = new_id();
        say(&mut server, bob, &[3], [&[CACHE_CATALOG][..], &id].concat());
        say(&mut server, alice, &[2], offer(id, BYTES, 0));
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 1, "to alice only: she may upload");
        assert_eq!(sent[0].1.last(), Some(&UPLOAD));
        say(&mut server, alice, &[2], chunk(id, 1));
        assert!(drain_outbox(&server).is_empty());
        say(&mut server, alice, &[2], chunk(id, 0));
        assert_eq!(ops(&server, bob), [(2, CACHE_OFFER)]);
        say(&mut server, bob, &[3], [&[CACHE_REQUEST][..], &id].concat());
        assert_eq!(chunks(&mut server, bob), [chunk(id, 0), chunk(id, 1)]);
        let need = [&[NEED][..], &id, &[2, 0], &[1, 0, 0, 0, 9, 0, 0, 0]].concat();
        say(&mut server, bob, &[3], need);
        assert_eq!(chunks(&mut server, bob), [chunk(id, 1)]);
        assert!(server.clips.deliveries.is_empty());
        let path = server.clips.clips[&id].path.clone();
        assert!(path.exists());
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn clips_are_removed_by_their_owner_or_if_nobody_minds() {
        for (flags, locked, by_owner, gone) in [
            (0, false, false, true),
            (0, true, false, false),
            (FLAG_PROTECTED, false, false, false),
            (FLAG_PROTECTED, true, true, true),
        ] {
            let (mut server, _, alice, bob) = room();
            let id = new_id();
            say(&mut server, alice, &[2], offer(id, BYTES, flags));
            server.config.content_removal_locked = locked;
            let from = if by_owner { alice } else { bob };
            say(&mut server, from, &[], [&[REMOVE][..], &id].concat());
            assert_eq!(server.clips.clips.is_empty(), gone);
        }
    }

    #[test]
    fn a_leaver_can_pass_clips_on_unless_they_were_removed() {
        for (keep, kicked) in [(false, false), (true, false), (true, true)] {
            let (mut server, admin, alice, bob) = room();
            server.peers.get_mut(&admin).unwrap().admitted = 1;
            server.peers.get_mut(&bob).unwrap().admitted = 2;
            let id = new_id();
            say(&mut server, bob, &[3], [&[CACHE_CATALOG][..], &id].concat());
            upload(&mut server, alice, id);
            server.config.keep_shared_media_on_leave = keep;
            server.peers.get_mut(&alice).unwrap().expelled = kicked;
            drain_outbox(&server);
            leave(&mut server, alice);
            let passed_on = keep && !kicked;
            assert_eq!(server.clips.clips.len(), usize::from(passed_on));
            let expected: &[(u16, u8)] = if passed_on {
                &[(3, HANDOVER), (1, CACHE_OFFER)]
            } else {
                &[(3, HANDOVER)]
            };
            assert_eq!(ops(&server, bob), expected);
        }
    }

    #[test]
    fn offers_must_make_sense_and_fit() {
        let (mut server, _, alice, _) = room();
        let id = new_id();
        let mut long_name = offer(id, BYTES, 0);
        long_name[NAME_AT - 2] = 3;
        for bad in [
            offer(Id::default(), BYTES, 0),
            offer(id, 0, 0),
            offer(id, BYTES, 4),
            offer(id, 97 << 20, 0),
            long_name,
        ] {
            say(&mut server, alice, &[2], bad);
            assert!(server.clips.clips.is_empty());
        }
        for _ in 0..4 {
            say(&mut server, alice, &[2], offer(new_id(), BYTES, 0));
        }
        assert_eq!(server.clips.clips.len(), 3, "three per player");
        server.config.video_clip_max_per_player = 9;
        server.config.clip_cache_max_megabytes = 1;
        say(&mut server, alice, &[2], offer(id, 1 << 20, 0));
        assert_eq!(server.clips.clips.len(), 1, "the others made room");
    }
}
