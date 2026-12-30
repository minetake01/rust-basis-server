//! Shared pictures the server keeps, so their sharer need not send them to everybody: ports of C#
//! `BasisNetworkImageCache` and the replay half of `BasisImageBandwidthGovernor`.
//!
//! A picture is announced to each player once. Its data only goes to those who ask, because only a
//! client knows whether it is near enough to care.

use super::*;
use std::collections::{BTreeMap, VecDeque};

pub(super) const SHARE_ID: &str = "BasisImagePickupManager";

const SPAWN: u8 = 1;
const CHUNK: u8 = 2;
const TRANSFORM: u8 = 3;
const DESPAWN: u8 = 4;
const ANIMATION_SPAWN: u8 = 6;
const ANIMATION_CHUNK: u8 = 7;
const CACHE_STATE: u8 = 8;
const CACHE_OFFER: u8 = 9;
const CACHE_REQUEST: u8 = 10;
const HANDOVER: u8 = 11;
const PERSISTENCE: u8 = 12;

/// Operation and id, in front of every message.
const HEADER: usize = 17;
/// Position and rotation.
const POSE: usize = 28;
const MAX_NAME: usize = 1024;
/// What C# counts for the place a chunk takes, on top of its bytes.
const SLOT: i64 = 8;
const MAX_QUEUED: usize = 256;
/// In a handover: nobody gets them.
pub(super) const NOBODY: u16 = u16::MAX;

type Id = [u8; 16];

/// A header and the chunks that belong to it.
struct Pieces {
    header: Vec<u8>,
    chunks: BTreeMap<u32, Vec<u8>>,
    total: u32,
}

impl Pieces {
    fn is_complete(&self) -> bool {
        self.chunks.len() == self.total as usize
    }
}

struct Image {
    owner: u16,
    sequence: u64,
    still: Pieces,
    /// Where the pose is in the header.
    pose_at: usize,
    /// The last message that moved the picture.
    moved: Option<Vec<u8>>,
    animation: Option<Pieces>,
    bytes: i64,
    /// Who knows about it, has it, and has its animation.
    offered: HashSet<u16>,
    delivered: HashSet<u16>,
    animated: HashSet<u16>,
}

impl Image {
    /// The header, with the picture where it is now.
    fn spawn(&self) -> Vec<u8> {
        let mut spawn = self.still.header.clone();
        if let Some(moved) = &self.moved {
            spawn[self.pose_at..self.pose_at + POSE].copy_from_slice(&moved[HEADER..HEADER + POSE]);
        }
        spawn
    }

    fn offer(&self) -> Vec<u8> {
        let mut offer = self.spawn();
        offer[0] = CACHE_OFFER;
        offer
    }

    fn is_animated(&self) -> bool {
        self.animation.as_ref().is_some_and(Pieces::is_complete)
    }

    fn animation_messages(&self) -> impl Iterator<Item = (u16, Vec<u8>)> + '_ {
        let pieces = self.animation.iter();
        let messages =
            pieces.flat_map(|p| std::iter::once(&p.header).chain(p.chunks.values()).cloned());
        messages.map(|message| (self.owner, message))
    }
}

/// Messages on their way to a player who asked for pictures, and what they may still use.
struct Replay {
    messages: VecDeque<(u16, Vec<u8>)>,
    tokens: f64,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Images {
    images: HashMap<Id, Image>,
    sequence: u64,
    replays: HashMap<u16, Replay>,
}

impl Images {
    /// What has to go before `owner` may store `cost` more; `None` if it cannot fit. Everybody has
    /// an equal share, and who is over it only pushes out their own pictures.
    fn make_room(&self, owner: u16, cost: i64, except: &Id, c: &ServerConfig) -> Option<Vec<Id>> {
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
fn read_spawn(payload: &[u8]) -> Option<(u32, usize)> {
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

fn is_animation(payload: &[u8]) -> bool {
    matches!(payload.first(), Some(&(ANIMATION_SPAWN | ANIMATION_CHUNK)))
}

impl Server {
    pub(super) fn is_blocked_animation(&self, from: SocketAddr, payload: &[u8]) -> bool {
        is_animation(payload) && self.may_not_animate(from)
    }

    fn may_not_animate(&self, addr: SocketAddr) -> bool {
        self.config.gifs_locked && !self.may(addr, admin::GLOBAL_LOCK)
    }

    /// Looks at a message about pictures that is being passed on.
    pub(super) fn observe_image(&mut self, from: SocketAddr, scene: &SceneData) {
        let sender = self.peers[&from].id;
        let payload = &scene.payload;
        let Some(header) = payload.get(..HEADER) else {
            return;
        };
        let mut id = Id::default();
        id.copy_from_slice(&header[1..]);
        if header[0] == PERSISTENCE {
            if let (Some(keep), [to]) = (payload.get(HEADER), &scene.recipients[..]) {
                if *to == sender {
                    self.set_media_persistence(from, *keep != 0);
                }
            }
            return;
        }
        if !self.config.image_cache_enabled {
            return;
        }
        match header[0] {
            SPAWN => self.store_image(sender, id, scene),
            ANIMATION_SPAWN => self.store_animation(sender, id, payload),
            CHUNK | ANIMATION_CHUNK => {
                self.store_chunk(sender, id, payload, header[0] == ANIMATION_CHUNK);
            }
            TRANSFORM if payload.len() == HEADER + POSE + 4 => {
                let image = self.images.images.get(&id);
                let Some((owner, moved)) = image.map(|i| (i.owner, i.moved.is_some())) else {
                    return;
                };
                let cost = if moved { 0 } else { payload.len() as i64 };
                if moved || self.reserve_image(owner, cost, &id) {
                    if let Some(image) = self.images.images.get_mut(&id) {
                        image.moved = Some(payload.clone());
                        image.bytes += cost;
                    }
                }
            }
            DESPAWN => {
                let image = self.images.images.get(&id);
                if image.is_some_and(|image| image.owner == sender) {
                    self.drop_image(&id);
                }
            }
            CACHE_REQUEST => self.serve_image(sender, from, &id),
            _ => {}
        }
    }

    fn reserve_image(&mut self, owner: u16, cost: i64, id: &Id) -> bool {
        let gone = self.images.make_room(owner, cost, id, &self.config);
        let fits = gone.is_some();
        for id in gone.unwrap_or_default() {
            self.drop_image(&id);
        }
        fits
    }

    fn store_image(&mut self, owner: u16, id: Id, scene: &SceneData) {
        let Some((total, pose_at)) = read_spawn(&scene.payload) else {
            return;
        };
        let bytes = scene.payload.len() as i64 + i64::from(total) * SLOT;
        if self.images.images.contains_key(&id) || !self.reserve_image(owner, bytes, &id) {
            return;
        }
        // Whoever the sharer sends it to does not need it from here.
        let have: HashSet<u16> = if scene.recipients.is_empty() {
            self.players().iter().map(|(player, _)| *player).collect()
        } else {
            scene.recipients.iter().copied().collect()
        };
        self.images.sequence += 1;
        let image = Image {
            owner,
            sequence: self.images.sequence,
            still: Pieces {
                header: scene.payload.clone(),
                chunks: BTreeMap::new(),
                total,
            },
            pose_at,
            moved: None,
            animation: None,
            bytes,
            offered: have.clone(),
            delivered: have.clone(),
            animated: have,
        };
        self.images.images.insert(id, image);
    }

    fn store_animation(&mut self, sender: u16, id: Id, payload: &[u8]) {
        // [format][size:4][chunks:4]
        let mut r = Reader::new(&payload[HEADER..]);
        let total = r.get_bytes(5).and_then(|_| r.get_i32());
        let Some(total) = total.ok().and_then(|total| u32::try_from(total).ok()) else {
            return;
        };
        let image = self.images.images.get(&id);
        let wanted = image.is_some_and(|image| image.owner == sender && image.animation.is_none());
        let bytes = payload.len() as i64 + i64::from(total) * SLOT;
        if total == 0 || !wanted || !self.reserve_image(sender, bytes, &id) {
            return;
        }
        if let Some(image) = self.images.images.get_mut(&id) {
            image.bytes += bytes;
            image.animation = Some(Pieces {
                header: payload.to_vec(),
                chunks: BTreeMap::new(),
                total,
            });
        }
    }

    fn store_chunk(&mut self, sender: u16, id: Id, payload: &[u8], animation: bool) {
        // [index:4][length:4][data]
        let mut r = Reader::new(&payload[HEADER..]);
        let (Ok(index), Ok(_)) = (r.get_u32(), r.get_i32()) else {
            return;
        };
        let image = self.images.images.get(&id);
        let pieces =
            image
                .filter(|image| image.owner == sender)
                .and_then(|image| match animation {
                    true => image.animation.as_ref(),
                    false => Some(&image.still),
                });
        let missing = |pieces: &Pieces| index < pieces.total && !pieces.chunks.contains_key(&index);
        let bytes = payload.len() as i64;
        if !pieces.is_some_and(missing) || !self.reserve_image(sender, bytes, &id) {
            return;
        }
        let Some(image) = self.images.images.get_mut(&id) else {
            return;
        };
        image.bytes += bytes;
        let pieces = match &mut image.animation {
            Some(pieces) if animation => pieces,
            _ => &mut image.still,
        };
        pieces.chunks.insert(index, payload.to_vec());
        let (complete, still) = (pieces.is_complete(), image.still.is_complete());
        if complete && !animation {
            self.report_image(sender, &id, true);
            self.offer_images(&[id], None);
        } else if complete && still {
            self.deliver_animation(&id);
        }
    }

    fn drop_image(&mut self, id: &Id) {
        if let Some(image) = self.images.images.remove(id) {
            if image.still.is_complete() {
                // The sharer has to send it to newcomers again.
                self.report_image(image.owner, id, false);
            }
        }
    }

    /// Tells a sharer whether the server has a picture of theirs.
    fn report_image(&mut self, owner: u16, id: &Id, held: bool) {
        let state = [&[CACHE_STATE][..], id, &[u8::from(held)]].concat();
        self.send_media(owner, SHARE_ID, owner, state);
    }

    /// Tells one player, or everybody, of pictures they do not know yet.
    fn offer_images(&mut self, ids: &[Id], only: Option<u16>) {
        let players = self.players().into_iter().map(|(player, _)| player);
        let players: Vec<u16> = players.filter(|p| only.is_none_or(|o| o == *p)).collect();
        for player in players {
            for id in ids {
                let Some(image) = self.images.images.get_mut(id) else {
                    continue;
                };
                let known = image.owner == player || image.delivered.contains(&player);
                if image.still.is_complete() && !known && image.offered.insert(player) {
                    let offer = image.offer();
                    self.send_media(player, SHARE_ID, player, offer);
                }
            }
        }
    }

    pub(super) fn offer_all_images(&mut self, player: u16) {
        let images = self.images.images.iter();
        let mut ids: Vec<(u64, Id)> = images.map(|(id, image)| (image.sequence, *id)).collect();
        ids.sort_unstable();
        let ids: Vec<Id> = ids.into_iter().map(|(_, id)| id).collect();
        self.offer_images(&ids, Some(player));
    }

    fn serve_image(&mut self, player: u16, addr: SocketAddr, id: &Id) {
        let animate = !self.may_not_animate(addr);
        let Some(image) = self.images.images.get_mut(id) else {
            return;
        };
        let ready = image.still.is_complete() && image.owner != player;
        if !ready || !image.delivered.insert(player) {
            return;
        }
        image.offered.insert(player);
        let owner = image.owner;
        let still = [image.spawn()].into_iter();
        let still = still
            .chain(image.moved.clone())
            .chain(image.still.chunks.values().cloned());
        let mut messages: Vec<(u16, Vec<u8>)> = still.map(|message| (owner, message)).collect();
        if animate && image.is_animated() {
            image.animated.insert(player);
            messages.extend(image.animation_messages());
        }
        self.queue_images(player, messages);
    }

    /// Sends an animation to those who only have the still picture.
    fn deliver_animation(&mut self, id: &Id) {
        let Some(image) = self.images.images.get(id) else {
            return;
        };
        if !image.still.is_complete() || !image.is_animated() {
            return;
        }
        let missing = |p: &&u16| **p != image.owner && !image.animated.contains(p);
        let missing: Vec<u16> = image.delivered.iter().filter(missing).copied().collect();
        for player in missing {
            let addr = self.player(player);
            if addr.is_none_or(|addr| self.may_not_animate(addr)) {
                continue;
            }
            if let Some(image) = self.images.images.get_mut(id) {
                image.animated.insert(player);
                let messages = image.animation_messages().collect();
                self.queue_images(player, messages);
            }
        }
    }

    /// Animations are allowed again.
    pub(super) fn resume_animations(&mut self) {
        if !self.config.gifs_locked {
            for id in self.images.images.keys().copied().collect::<Vec<_>>() {
                self.deliver_animation(&id);
            }
        }
    }

    fn image_rate(&self) -> f64 {
        f64::from(self.config.image_download_mbps) * 125_000.0
    }

    fn queue_images(&mut self, player: u16, messages: Vec<(u16, Vec<u8>)>) {
        let (tokens, at) = (self.image_rate() * 2.0, Instant::now());
        let replay = self.images.replays.entry(player).or_insert(Replay {
            messages: VecDeque::new(),
            tokens,
            at,
        });
        replay.messages.extend(messages);
        self.update_images(at);
    }

    /// Sends queued pictures as fast as the setting and each connection allow.
    pub(super) fn update_images(&mut self, now: Instant) {
        if self.images.replays.is_empty() {
            return;
        }
        let rate = self.image_rate();
        let mut replays = std::mem::take(&mut self.images.replays);
        replays.retain(|player, replay| {
            let gained = now.duration_since(replay.at).as_secs_f64() * rate;
            replay.tokens = (replay.tokens + gained).min(rate * 2.0);
            replay.at = now;
            while (replay.tokens > 0.0 || rate <= 0.0) && self.media_backlog(*player) < MAX_QUEUED {
                let Some((owner, message)) = replay.messages.pop_front() else {
                    break;
                };
                replay.tokens -= message.len() as f64;
                self.send_media(*player, SHARE_ID, owner, message);
            }
            !replay.messages.is_empty()
        });
        self.images.replays = replays;
    }

    /// What a player shared goes with them, or to `heir`.
    pub(super) fn leave_images(&mut self, player: u16, heir: Option<u16>) {
        self.images.replays.remove(&player);
        let mut handed = Vec::new();
        for (id, image) in &mut self.images.images {
            for list in [
                &mut image.offered,
                &mut image.delivered,
                &mut image.animated,
            ] {
                list.remove(&player);
            }
            if let Some(heir) = heir.filter(|_| image.owner == player && image.still.is_complete())
            {
                image.owner = heir;
                image.offered.clear();
                image.delivered.clear();
                image.animated.clear();
                handed.push(*id);
            }
        }
        self.images.images.retain(|_, image| image.owner != player);
        self.announce_heir(SHARE_ID, HANDOVER, player, heir);
        for id in &handed {
            self.report_image(heir.unwrap_or(NOBODY), id, true);
        }
        self.offer_images(&handed, None);
    }

    // ---- shared with clips

    /// Tells everybody who now owns what a player shared.
    pub(super) fn announce_heir(&mut self, share: &str, op: u8, leaver: u16, heir: Option<u16>) {
        let heir = heir.unwrap_or(NOBODY);
        let notice = [&[op][..], &leaver.to_le_bytes(), &heir.to_le_bytes()].concat();
        for (player, _) in self.players() {
            self.send_media(player, share, player, notice.clone());
        }
    }

    /// Sends a message of the server about shared media, as if it came from the player `stamp`.
    /// The relay never lets a player pose as the receiver, so clients trust their own id.
    pub(super) fn send_media(&mut self, to: u16, share: &str, stamp: u16, payload: Vec<u8>) {
        let Some((addr, &message_index)) = self.player(to).zip(self.net_ids.get(share)) else {
            return;
        };
        let scene = SceneData {
            message_index,
            recipients: Vec::new(),
            payload,
        };
        let message = build_server_scene_data(stamp, &scene);
        self.send_reliable(addr, DIRECT_SCENE_CHANNEL, &message);
    }

    /// Packets of shared media still waiting to be sent to a player.
    pub(super) fn media_backlog(&self, player: u16) -> usize {
        let peer = self.player(player).and_then(|addr| self.peers.get(&addr));
        let lane = DIRECT_SCENE_CHANNEL * 4 + RELIABLE_ORDERED;
        peer.and_then(|peer| peer.senders.get(&lane))
            .map_or(0, Sender::waiting)
    }

    pub(super) fn set_media_persistence(&mut self, from: SocketAddr, keep: bool) {
        if let Some(peer) = self.peers.get_mut(&from) {
            peer.keeps_media = keep;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    const ID: Id = [7; 16];
    const INDEX: u16 = 5;

    fn spawn(id: Id, chunks: i32) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(SPAWN);
        w.put_bytes(&id);
        w.put_u16(2);
        w.put_u8(3);
        w.put_bytes(b"bob");
        w.put_bytes(&[0; 12]);
        w.put_i32(chunks);
        w.put_bytes(&[1; POSE + 4]);
        w.into_vec()
    }

    fn piece(op: u8, id: Id, index: i32) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(op);
        w.put_bytes(&id);
        w.put_i32(index);
        w.put_i32(3);
        w.put_bytes(&[9; 3]);
        w.into_vec()
    }

    fn animation(id: Id) -> Vec<u8> {
        [&[ANIMATION_SPAWN][..], &id, &[0; 5], &[1, 0, 0, 0], &[0; 8]].concat()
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

    /// `(stamp, payload)` of what the server itself sent.
    fn heard(server: &Server, to: SocketAddr) -> Vec<(u16, Vec<u8>)> {
        let sent = sent_on(server, to, DIRECT_SCENE_CHANNEL).into_iter();
        let split = |m: Vec<u8>| (u16::from_le_bytes([m[0], m[1]]), m[4..].to_vec());
        sent.map(split).collect()
    }

    fn room() -> (Server, SocketAddr, SocketAddr, SocketAddr) {
        let (mut server, admin, alice, bob) = server_with_players();
        server.net_ids.insert(SHARE_ID.into(), INDEX);
        (server, admin, alice, bob)
    }

    /// Alice (2) shares a picture with the admin (1); bob (3) is too far away.
    fn share(server: &mut Server, alice: SocketAddr) {
        say(server, alice, &[1], spawn(ID, 2));
        say(server, alice, &[1], piece(CHUNK, ID, 1));
        say(server, alice, &[1], piece(CHUNK, ID, 0));
    }

    fn ask(id: Id) -> Vec<u8> {
        [&[CACHE_REQUEST][..], &id].concat()
    }

    #[test]
    fn who_did_not_get_a_picture_is_told_and_may_ask_once() {
        let (mut server, admin, alice, bob) = room();
        share(&mut server, alice);
        let sent = drain_outbox(&server);
        let on_direct = |p: &[u8]| p[3] / 4 == DIRECT_SCENE_CHANNEL;
        let count = |to| {
            sent.iter()
                .filter(|(a, p)| *a == to && on_direct(p))
                .count()
        };
        assert_eq!((count(admin), count(alice), count(bob)), (0, 1, 1));
        // The picture has been moved since.
        let moved = [&[TRANSFORM][..], &ID, &[8; POSE + 4]].concat();
        say(&mut server, admin, &[], moved.clone());
        say(&mut server, bob, &[3], ask(ID));
        let got = heard(&server, bob);
        let mut header = spawn(ID, 2);
        let at = header.len() - 4 - POSE;
        header[at..at + POSE].fill(8);
        let expected = [header, moved, piece(CHUNK, ID, 0), piece(CHUNK, ID, 1)];
        assert_eq!(got, expected.map(|message| (2, message)));
        say(&mut server, bob, &[3], ask(ID));
        assert!(heard(&server, bob).is_empty());
    }

    #[test]
    fn newcomers_are_offered_what_is_there() {
        let (mut server, _, alice, _) = room();
        share(&mut server, alice);
        say(&mut server, alice, &[1], spawn([8; 16], 2));
        let dave = add_peer(&mut server, 9, "did:key:dave");
        drain_outbox(&server);
        server.offer_all_images(9);
        let mut offer = spawn(ID, 2);
        offer[0] = CACHE_OFFER;
        assert_eq!(heard(&server, dave), [(9, offer)], "not the unfinished one");
        server.offer_all_images(9);
        assert!(heard(&server, dave).is_empty());
        let gone = [&[DESPAWN][..], &ID].concat();
        say(&mut server, dave, &[], gone.clone());
        assert_eq!(server.images.images.len(), 2, "not dave's");
        say(&mut server, alice, &[], gone);
        assert_eq!(server.images.images.len(), 1);
    }

    #[test]
    fn animations_wait_until_they_are_allowed() {
        let (mut server, admin, alice, bob) = room();
        share(&mut server, alice);
        say(&mut server, alice, &[1], animation(ID));
        say(&mut server, alice, &[1], piece(ANIMATION_CHUNK, ID, 0));
        server.config.gifs_locked = true;
        say(&mut server, bob, &[3], ask(ID));
        assert_eq!(heard(&server, bob).len(), 3);
        server.config.gifs_locked = false;
        server.resume_animations();
        let got = heard(&server, bob);
        assert_eq!(
            got,
            [animation(ID), piece(ANIMATION_CHUNK, ID, 0)].map(|m| (2, m))
        );
        let _ = admin;
    }

    #[test]
    fn a_leaver_can_pass_pictures_on() {
        for keep in [false, true] {
            let (mut server, admin, alice, bob) = room();
            server.peers.get_mut(&admin).unwrap().admitted = 1;
            server.peers.get_mut(&bob).unwrap().admitted = 2;
            share(&mut server, alice);
            let choice = [&[PERSISTENCE][..], &ID, &[u8::from(keep)]].concat();
            say(&mut server, alice, &[2], choice);
            drain_outbox(&server);
            leave(&mut server, alice);
            let told = heard(&server, bob);
            let heir = if keep { 1 } else { NOBODY };
            let notice = [&[HANDOVER, 2, 0][..], &heir.to_le_bytes()].concat();
            assert_eq!(told[0], (3, notice));
            assert_eq!(told.len(), 1 + usize::from(keep), "offered again");
            assert_eq!(server.images.images.len(), usize::from(keep));
        }
    }

    #[test]
    fn a_full_cache_drops_the_oldest_of_whoever_takes_most() {
        let (mut server, _, alice, bob) = room();
        server.config.image_cache_max_megabytes = 1;
        server.config.image_cache_min_owner_megabytes = 0;
        // Each costs a bit over 400 kB for its places.
        let big = |n: u8| spawn([n; 16], 50_000);
        for n in 1..=3 {
            say(&mut server, alice, &[1], big(n));
        }
        let held = |server: &Server| {
            let mut ids: Vec<u8> = server.images.images.keys().map(|id| id[0]).collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(held(&server), [2, 3]);
        say(&mut server, bob, &[1], big(4));
        assert_eq!(held(&server), [3, 4]);
        say(&mut server, bob, &[1], spawn([5; 16], i32::MAX));
        assert_eq!(held(&server), [3, 4], "no room for that one");
        server.config.image_cache_enabled = false;
        say(&mut server, bob, &[1], spawn([6; 16], 1));
        assert_eq!(held(&server), [3, 4]);
    }

    #[test]
    fn broken_headers_are_ignored() {
        let whole = spawn(ID, 1);
        for length in 0..whole.len() - 4 {
            assert!(read_spawn(&whole[..length]).is_none(), "{length}");
        }
        let endless = [&whole[..HEADER + 2], &[0xFF; 60]].concat();
        assert!(read_spawn(&endless).is_none());
        assert!(read_spawn(&spawn(ID, -1)).is_none());
    }
}
