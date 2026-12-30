//! Shared screens: a port of C# `BasisNetworkScreenShare`. The server decides who may share, tells
//! everybody where the screens are and passes frames on to those who watch.

use super::*;
use basis_protocol::dotnet;

pub(super) const CONTROL_ID: u16 = 66;
pub(super) const CONTROL_NAME: &str = "basis.screenshare.control";
pub(super) const MEDIA_ID: u16 = 67;
pub(super) const MEDIA_NAME: &str = "basis.screenshare.media";

const START: u8 = 0;
const STOP: u8 = 1;
const POSE: u8 = 2;
const WATCH: u8 = 3;
const KEYFRAME: u8 = 4;
const INFO: u8 = 5;
const LOCK: u8 = 6;
const MOVE: u8 = 7;
const ACCEPTED: u8 = 10;
const REFUSED: u8 = 11;
const ANNOUNCE: u8 = 12;
const ENDED: u8 = 13;
const VIEWERS: u8 = 16;
const POLICY: u8 = 17;
const CONGESTION: u8 = 18;

const NO_PERMISSION: u8 = 1;
const TOO_MANY: u8 = 2;
const INVALID: u8 = 3;
const LOCKED: u8 = 4;

const POSE_BYTES: usize = 32;
const MAX_TITLE: usize = 64;
const MAX_DIMENSION: u16 = 4096;
const MAX_CHUNK: usize = 1100;
const MAX_FRAME: usize = 4 * 1024 * 1024;
const REORDER_FRAMES: u32 = 64;
/// Packets waiting for one viewer before they miss frames.
const VIEWER_QUEUE: usize = 400;
const KEY_REQUEST_INTERVAL: Duration = Duration::from_millis(500);
const CONGESTION_INTERVAL: Duration = Duration::from_millis(250);
/// The pieces of a frame are spread over these, so one lost packet does not hold up the others.
const VIDEO_LANES: [u8; 3] = [61, 62, 63];
const AUDIO_LANE: u8 = 63;

/// Bytes a stream may use: two seconds' worth of the allowed rate.
#[derive(Default)]
struct Budget(Option<(f64, Instant)>);

impl Budget {
    /// `rate` in bytes per second; zero or less means no limit.
    fn take(&mut self, rate: f64, bytes: usize, now: Instant) -> bool {
        if rate <= 0.0 {
            return true;
        }
        let ceiling = rate * 2.0;
        let (tokens, last) = self.0.unwrap_or((ceiling, now));
        let tokens = tokens + rate * now.duration_since(last).as_secs_f64();
        let left = tokens.min(ceiling) - bytes as f64;
        let enough = left >= 0.0;
        let kept = if enough { left } else { left + bytes as f64 };
        self.0 = Some((kept, now));
        enough
    }
}

/// Who gets the pieces of a frame, decided when its first one arrives.
#[derive(Default)]
struct Route {
    sequence: u32,
    cancelled: bool,
    targets: Vec<u16>,
}

pub(super) struct Session {
    /// Size, frame rate and title as clients read them, and where the screen is.
    info: Vec<u8>,
    pose: Vec<u8>,
    /// Viewers, and whether each has to wait for a whole picture.
    viewers: HashMap<u16, bool>,
    ingress: Budget,
    egress: Budget,
    key_requested: Option<Instant>,
    dropping: bool,
    routes: HashMap<u32, Route>,
    newest: Option<u32>,
    congestion: Option<(Instant, u16)>,
}

struct Chunk {
    sequence: u32,
    audio: bool,
    is_key: bool,
    index: u16,
}

impl Chunk {
    fn read(data: &[u8]) -> Option<Self> {
        let mut r = Reader::new(data);
        let sequence = r.get_u32().ok()?;
        let (kind, flags) = (r.get_u8().ok()?, r.get_u8().ok()?);
        let (index, count) = (r.get_u16().ok()?, r.get_u16().ok()?);
        let most = MAX_FRAME.div_ceil(MAX_CHUNK);
        if kind > 1 || usize::from(count) > most || index >= count {
            return None;
        }
        if index == 0 {
            let _time = r.get_i64().ok()?;
            let total = usize::try_from(r.get_i32().ok()?).ok()?;
            let pieces = total.div_ceil(MAX_CHUNK);
            if total == 0 || total > MAX_FRAME || pieces != usize::from(count) {
                return None;
            }
        }
        (1..=MAX_CHUNK).contains(&r.remaining()).then_some(Self {
            sequence,
            audio: kind == 1,
            is_key: flags & 1 != 0,
            index,
        })
    }
}

/// `[width:2][height:2][fps][audio][title]`, as the others are told it.
fn read_info(r: &mut Reader<'_>) -> Option<Vec<u8>> {
    let (width, height) = (r.get_u16().ok()?, r.get_u16().ok()?);
    let (fps, audio) = (r.get_u8().ok()?, r.get_bool().ok()?);
    let title = r.get_string().ok()?;
    let sizes = 16..=MAX_DIMENSION;
    if !sizes.contains(&width) || !sizes.contains(&height) || !(1..=120).contains(&fps) {
        return None;
    }
    let mut w = Writer::new();
    w.put_u16(width);
    w.put_u16(height);
    w.put_u8(fps);
    w.put_bool(audio);
    w.put_string(&dotnet::truncate(&title, MAX_TITLE));
    Some(w.into_vec())
}

/// Position, rotation and scale, if they make sense.
fn read_pose(r: &mut Reader<'_>) -> Option<Vec<u8>> {
    let bytes = r.get_bytes(POSE_BYTES).ok()?;
    let mut values = [0.0f32; 8];
    let mut fields = Reader::new(bytes);
    for value in &mut values {
        *value = fields.get_f32().ok().filter(|value| value.is_finite())?;
    }
    let [x, y, z, rotation @ .., scale] = values;
    let near = [x, y, z].iter().all(|at| at.abs() <= 100_000.0);
    let length: f32 = rotation.iter().map(|part| part * part).sum();
    let sensible = near && length > 0.5 && length < 1.5 && (0.05..=20.0).contains(&scale);
    sensible.then(|| bytes.to_vec())
}

fn control(op: u8, body: &[u8]) -> Vec<u8> {
    [&CONTROL_ID.to_le_bytes()[..], &[op], body].concat()
}

fn announcement(sharer: u16, session: &Session) -> Vec<u8> {
    let sharer = sharer.to_le_bytes();
    control(
        ANNOUNCE,
        &[&sharer[..], &session.info, &session.pose].concat(),
    )
}

impl Server {
    pub(super) fn handle_screen_control(&mut self, from: SocketAddr, body: &[u8]) {
        let sender = self.peers[&from].id;
        let mut r = Reader::new(body);
        match r.get_u8() {
            Ok(START) => self.start_screen(from, sender, &mut r),
            Ok(INFO) => {
                let Some(info) = read_info(&mut r) else {
                    return;
                };
                let Some(session) = self.screens.get_mut(&sender) else {
                    return;
                };
                session.info = info;
                session.viewers.values_mut().for_each(|key| *key = true);
                let message = announcement(sender, session);
                self.tell_all_but(Some(sender), &message);
            }
            Ok(STOP) => self.end_screen(sender),
            Ok(POSE) => self.move_screen(sender, sender, &mut r),
            Ok(MOVE) => {
                if let Ok(sharer) = r.get_u16() {
                    self.move_screen(sender, sharer, &mut r);
                }
            }
            Ok(WATCH) => {
                if let (Ok(sharer), Ok(watching)) = (r.get_u16(), r.get_bool()) {
                    self.watch_screen(sender, sharer, watching);
                }
            }
            Ok(KEYFRAME) => {
                let sharer = r.get_u16().unwrap_or(sender);
                let session = self.screens.get_mut(&sharer);
                if let Some(key) = session.and_then(|session| session.viewers.get_mut(&sender)) {
                    *key = true;
                    self.request_keyframe(sharer, false);
                }
            }
            Ok(LOCK) => {
                if let (Ok(locked), true) = (r.get_bool(), self.may(from, admin::GLOBAL_LOCK)) {
                    self.lock_screens(locked);
                }
            }
            _ => {}
        }
    }

    fn start_screen(&mut self, from: SocketAddr, sender: u16, r: &mut Reader<'_>) {
        let (info, pose) = (read_info(r), read_pose(r));
        let most = self.config.screen_share_max_concurrent;
        let full = most > 0 && self.screens.len() >= most as usize;
        let reason = if info.is_none() || pose.is_none() {
            INVALID
        } else if !self.may(from, "basis.screenshare") {
            NO_PERMISSION
        } else if self.config.screen_share_locked && !self.may(from, admin::GLOBAL_LOCK) {
            LOCKED
        } else if full && !self.screens.contains_key(&sender) {
            TOO_MANY
        } else {
            0
        };
        let (Some(info), Some(pose), 0) = (info, pose, reason) else {
            self.refuse_screen(sender, reason);
            return;
        };
        info!("Screen share started by player {sender}");
        // Starting again keeps the viewers.
        let before = self.screens.remove(&sender);
        let mut session = Session {
            info,
            pose,
            viewers: HashMap::new(),
            ingress: Budget::default(),
            egress: Budget::default(),
            key_requested: None,
            dropping: false,
            routes: HashMap::new(),
            newest: None,
            congestion: None,
        };
        if let Some(before) = before {
            let viewers = before.viewers.into_keys();
            session.viewers = viewers.map(|viewer| (viewer, true)).collect();
            (session.ingress, session.egress) = (before.ingress, before.egress);
            session.key_requested = before.key_requested;
            session.congestion = before.congestion;
        }
        let rate = self.screen_kilobits().to_le_bytes();
        let viewers = (session.viewers.len() as u16).to_le_bytes();
        let accepted = control(ACCEPTED, &[&rate[..], &viewers].concat());
        let message = announcement(sender, &session);
        self.screens.insert(sender, session);
        self.send_plugin(sender, &accepted);
        self.tell_all_but(Some(sender), &message);
    }

    fn screen_kilobits(&self) -> u32 {
        self.config.screen_share_max_kbps.max(500) as u32
    }

    fn refuse_screen(&mut self, player: u16, reason: u8) {
        info!("Screen share refused for player {player}, reason {reason}");
        self.send_plugin(player, &control(REFUSED, &[reason]));
    }

    fn move_screen(&mut self, mover: u16, sharer: u16, r: &mut Reader<'_>) {
        let Some(session) = self.screens.get_mut(&sharer) else {
            return;
        };
        if let Some(pose) = read_pose(r) {
            session.pose = pose;
            let place = [&sharer.to_le_bytes()[..], &session.pose].concat();
            self.tell_all_but(Some(mover), &control(POSE, &place));
        }
    }

    fn watch_screen(&mut self, viewer: u16, sharer: u16, watching: bool) {
        let Some(session) = self.screens.get_mut(&sharer).filter(|_| sharer != viewer) else {
            return;
        };
        let known = session.viewers.contains_key(&viewer);
        if watching {
            session.viewers.entry(viewer).or_insert(true);
            self.request_keyframe(sharer, !known);
        } else {
            session.viewers.remove(&viewer);
        }
        if known != watching {
            self.report_viewers(sharer);
        }
    }

    fn request_keyframe(&mut self, sharer: u16, at_once: bool) {
        let now = Instant::now();
        let Some(session) = self.screens.get_mut(&sharer) else {
            return;
        };
        let recent = |at: Instant| now.duration_since(at) < KEY_REQUEST_INTERVAL;
        if at_once || !session.key_requested.is_some_and(recent) {
            session.key_requested = Some(now);
            self.send_plugin(sharer, &control(KEYFRAME, &[]));
        }
    }

    fn report_viewers(&mut self, sharer: u16) {
        if let Some(session) = self.screens.get(&sharer) {
            let viewers = session.viewers.len() as u16;
            self.send_plugin(sharer, &control(VIEWERS, &viewers.to_le_bytes()));
        }
    }

    fn lock_screens(&mut self, locked: bool) {
        self.config.screen_share_locked = locked;
        self.save_settings(&["ScreenShareLocked"]);
        self.tell_all_but(None, &control(POLICY, &[u8::from(locked)]));
        if locked {
            for sharer in self.screens.keys().copied().collect::<Vec<_>>() {
                let addr = self.player(sharer);
                if !addr.is_some_and(|addr| self.may(addr, admin::GLOBAL_LOCK)) {
                    self.refuse_screen(sharer, LOCKED);
                    self.end_screen(sharer);
                }
            }
        }
        let state = if locked { "DISABLED" } else { "ENABLED" };
        let notice = format!("Screen sharing has been globally {state} by an admin.");
        info!("{notice}");
        let notice = build_admin_text(ADMIN_MESSAGE_ALL, &notice);
        self.broadcast_reliable_all(ADMIN_CHANNEL, &notice);
    }

    fn end_screen(&mut self, sharer: u16) {
        if self.screens.remove(&sharer).is_some() {
            info!("Screen share by player {sharer} ended");
            let message = control(ENDED, &sharer.to_le_bytes());
            self.tell_all_but(Some(sharer), &message);
        }
    }

    fn tell_all_but(&mut self, except: Option<u16>, message: &[u8]) {
        for (player, _) in self.players() {
            if Some(player) != except {
                self.send_plugin(player, message);
            }
        }
    }

    /// A player has said that they want to hear about screens.
    pub(super) fn show_screens(&mut self, player: u16) {
        let locked = u8::from(self.config.screen_share_locked);
        let mut messages = vec![control(POLICY, &[locked])];
        for (sharer, session) in self.screens.iter().filter(|(id, _)| **id != player) {
            messages.push(announcement(*sharer, session));
        }
        for message in messages {
            self.send_plugin(player, &message);
        }
    }

    pub(super) fn leave_screens(&mut self, player: u16) {
        self.end_screen(player);
        let watched = |session: &mut Session| session.viewers.remove(&player).is_some();
        let sessions = self.screens.iter_mut();
        let left: Vec<u16> = sessions
            .filter_map(|(sharer, session)| watched(session).then_some(*sharer))
            .collect();
        for sharer in left {
            self.report_viewers(sharer);
        }
    }

    // ---- frames

    /// Packets of screens still waiting to be sent to a player.
    fn screen_backlog(&self, player: u16) -> usize {
        let Some(peer) = self.player(player).and_then(|addr| self.peers.get(&addr)) else {
            return 0;
        };
        let waiting = |lane: u8, delivery: u8| {
            let sender = peer.senders.get(&(lane * 4 + delivery));
            sender.map_or(0, Sender::waiting)
        };
        let video = VIDEO_LANES.iter();
        video
            .map(|lane| waiting(*lane, relays::RELIABLE_UNORDERED))
            .sum::<usize>()
            + waiting(AUDIO_LANE, RELIABLE_ORDERED)
    }

    pub(super) fn handle_screen_media(&mut self, from: SocketAddr, body: &[u8]) {
        let sharer = self.peers[&from].id;
        let Some(chunk) = Chunk::read(body) else {
            return;
        };
        let Some(mut session) = self.screens.remove(&sharer) else {
            return;
        };
        let wants_key = self.relay_screen(sharer, &mut session, &chunk, body);
        self.screens.insert(sharer, session);
        if wants_key {
            self.request_keyframe(sharer, false);
        }
    }

    /// Whether some viewer needs a whole picture to go on.
    fn relay_screen(
        &mut self,
        sharer: u16,
        session: &mut Session,
        chunk: &Chunk,
        body: &[u8],
    ) -> bool {
        let now = Instant::now();
        self.report_congestion(sharer, session, now);
        let mut wants_key = false;
        let slot = chunk.sequence % REORDER_FRAMES;
        if !chunk.audio {
            let age = |newest: u32| newest.wrapping_sub(chunk.sequence) as i32;
            if session
                .newest
                .is_some_and(|newest| age(newest) >= REORDER_FRAMES as i32)
            {
                return false;
            }
            let known = session.routes.get(&slot);
            if known.is_none_or(|route| route.sequence != chunk.sequence) {
                if session.newest.is_none_or(|newest| age(newest) < 0) {
                    session.newest = Some(chunk.sequence);
                }
                let (targets, missing) = self.video_targets(session, chunk.is_key);
                wants_key = missing;
                let route = Route {
                    sequence: chunk.sequence,
                    cancelled: false,
                    targets,
                };
                session.routes.insert(slot, route);
            }
            if session.routes[&slot].cancelled {
                return wants_key;
            }
        }
        let ingress = f64::from(self.screen_kilobits()) * 125.0 * 1.5;
        if !session.ingress.take(ingress, body.len(), now) {
            return drop_chunk(session, chunk) || wants_key;
        }
        let targets = if chunk.audio {
            self.audio_targets(session)
        } else {
            session.routes[&slot].targets.clone()
        };
        if targets.is_empty() {
            return wants_key;
        }
        let egress = f64::from(self.config.screen_share_egress_mbps) * 125_000.0;
        let bytes = (body.len() + 4) * targets.len();
        if !session.egress.take(egress, bytes, now) {
            return drop_chunk(session, chunk) || wants_key;
        }
        let (lane, delivery) = if chunk.audio {
            (AUDIO_LANE, RELIABLE_ORDERED)
        } else {
            session.dropping = false;
            let lane = VIDEO_LANES[usize::from(chunk.index) % VIDEO_LANES.len()];
            (lane, relays::RELIABLE_UNORDERED)
        };
        let ids = [MEDIA_ID.to_le_bytes(), sharer.to_le_bytes()].concat();
        let message = [&ids[..], body].concat();
        for target in targets {
            if let Some(addr) = self.player(target) {
                self.send_as(addr, lane, &message, delivery);
            }
        }
        wants_key
    }

    fn takes_media(&self, player: u16) -> bool {
        self.player(player).is_some() && self.is_subscribed(player, MEDIA_ID)
    }

    fn audio_targets(&self, session: &Session) -> Vec<u16> {
        let viewers = session.viewers.keys().copied();
        viewers
            .filter(|viewer| self.takes_media(*viewer))
            .filter(|viewer| self.screen_backlog(*viewer) <= VIEWER_QUEUE)
            .collect()
    }

    /// Who gets a new frame, and whether somebody needs a whole picture first.
    fn video_targets(&self, session: &mut Session, is_key: bool) -> (Vec<u16>, bool) {
        let (mut targets, mut missing) = (Vec::new(), false);
        for (viewer, needs_key) in &mut session.viewers {
            if !self.takes_media(*viewer) {
                continue;
            }
            if self.screen_backlog(*viewer) > VIEWER_QUEUE {
                *needs_key = true;
                missing = true;
            } else if *needs_key && !is_key {
                missing = true;
            } else {
                *needs_key = false;
                targets.push(*viewer);
            }
        }
        (targets, missing)
    }

    fn report_congestion(&mut self, sharer: u16, session: &mut Session, now: Instant) {
        let recent = |(at, _): (Instant, u16)| now.duration_since(at) < CONGESTION_INTERVAL;
        if session.congestion.is_some_and(recent) {
            return;
        }
        let backlogs = session.viewers.keys();
        let worst = backlogs.map(|viewer| self.screen_backlog(*viewer)).max();
        let worst = worst.unwrap_or(0).min(usize::from(u16::MAX)) as u16;
        let before = session.congestion.replace((now, worst));
        if worst != 0 || before.is_none_or(|(_, reported)| reported != 0) {
            self.send_plugin(sharer, &control(CONGESTION, &worst.to_le_bytes()));
        }
    }
}

/// Gives up on the frame a chunk belongs to. Whether its viewers need a whole picture now.
fn drop_chunk(session: &mut Session, chunk: &Chunk) -> bool {
    let slot = chunk.sequence % REORDER_FRAMES;
    let Some(route) = session.routes.get_mut(&slot).filter(|_| !chunk.audio) else {
        return false;
    };
    route.cancelled = true;
    for target in std::mem::take(&mut route.targets) {
        if let Some(needs_key) = session.viewers.get_mut(&target) {
            *needs_key = true;
        }
    }
    !std::mem::replace(&mut session.dropping, true)
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    fn info(title: &str) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u16(1280);
        w.put_u16(720);
        w.put_u8(30);
        w.put_bool(false);
        w.put_string(title);
        w.into_vec()
    }

    fn pose(x: f32) -> Vec<u8> {
        let values = [x, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0f32];
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn say(server: &mut Server, from: SocketAddr, op: u8, body: &[u8]) {
        drain_outbox(server);
        server
            .handle_plugin_message(from, &control(op, body))
            .unwrap();
    }

    fn start(server: &mut Server, from: SocketAddr) {
        say(server, from, START, &[info("Desk"), pose(0.0)].concat());
    }

    fn heard(server: &Server, to: SocketAddr) -> Vec<Vec<u8>> {
        let sent = drain_outbox(server).into_iter();
        let own = sent.filter(|(addr, p)| *addr == to && p[0] & 0x1F == PROP_CHANNELED);
        own.map(|(_, p)| p[CHANNELED_HEADER..].to_vec()).collect()
    }

    fn frame(sequence: u32, key: bool, index: u16, count: u16) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u16(MEDIA_ID);
        w.put_u32(sequence);
        w.put_u8(0);
        w.put_u8(u8::from(key));
        w.put_u16(index);
        w.put_u16(count);
        if index == 0 {
            w.put_i64(0);
            w.put_i32(i32::from(count - 1) * MAX_CHUNK as i32 + 3);
        }
        w.put_bytes(&[1, 2, 3]);
        w.into_vec()
    }

    #[test]
    fn screens_are_announced_moved_and_ended() {
        let (mut server, _, alice, bob) = server_with_players();
        start(&mut server, alice);
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 3);
        let to = |addr| {
            let (_, packet) = sent.iter().find(|(to, _)| *to == addr).unwrap();
            packet[CHANNELED_HEADER..].to_vec()
        };
        assert_eq!(to(alice), control(ACCEPTED, &[224, 46, 0, 0, 0, 0]));
        let expected = control(ANNOUNCE, &[&[2, 0][..], &info("Desk"), &pose(0.0)].concat());
        assert_eq!(to(bob), expected);
        say(&mut server, bob, MOVE, &[&[2, 0][..], &pose(5.0)].concat());
        let moved = control(POSE, &[&[2, 0][..], &pose(5.0)].concat());
        assert_eq!(heard(&server, alice), [moved]);
        server.show_screens(3);
        assert_eq!(
            heard(&server, bob).len(),
            2,
            "whether it is locked, and one"
        );
        leave(&mut server, alice);
        assert!(heard(&server, bob).contains(&control(ENDED, &[2, 0])));
    }

    #[test]
    fn who_may_not_share_is_told_why() {
        let (mut server, admin, alice, bob) = server_with_players();
        say(
            &mut server,
            alice,
            START,
            &[info("x"), vec![0; 32]].concat(),
        );
        assert_eq!(heard(&server, alice), [control(REFUSED, &[INVALID])]);
        server.config.screen_share_max_concurrent = 1;
        start(&mut server, alice);
        start(&mut server, bob);
        assert_eq!(heard(&server, bob), [control(REFUSED, &[TOO_MANY])]);
        say(&mut server, bob, LOCK, &[1]);
        assert!(!server.config.screen_share_locked);
        say(&mut server, admin, LOCK, &[1]);
        let told = heard(&server, alice);
        assert_eq!(
            told[..2],
            [control(POLICY, &[1]), control(REFUSED, &[LOCKED])]
        );
        assert!(server.screens.is_empty());
        start(&mut server, alice);
        assert_eq!(heard(&server, alice), [control(REFUSED, &[LOCKED])]);
        let node = "basis.screenshare";
        server.permissions.set_group_node("default", node, false);
        start(&mut server, bob);
        assert_eq!(heard(&server, bob), [control(REFUSED, &[NO_PERMISSION])]);
    }

    #[test]
    fn viewers_start_with_a_whole_picture() {
        let (mut server, _, alice, bob) = server_with_players();
        start(&mut server, alice);
        say(&mut server, bob, WATCH, &[2, 0, 1]);
        let told = heard(&server, alice);
        assert_eq!(told, [control(KEYFRAME, &[]), control(VIEWERS, &[1, 0])]);
        let mut show = |sequence, key, index| {
            let message = frame(sequence, key, index, 2);
            drain_outbox(&server);
            server.handle_plugin_message(alice, &message).unwrap();
            let sent = drain_outbox(&server).into_iter();
            let mut own = sent.filter(|(to, _)| *to == bob);
            let (_, packet) = own.next()?;
            let relayed = [&message[..2], &[2, 0], &message[2..]].concat();
            assert_eq!(packet[CHANNELED_HEADER..], relayed);
            Some(packet[3])
        };
        assert_eq!(show(1, false, 0), None);
        assert_eq!(show(2, true, 0), Some(61 * 4));
        assert_eq!(show(2, true, 1), Some(62 * 4));
        assert_eq!(show(3, false, 1), Some(62 * 4), "pieces come in any order");
        assert_eq!(show(1, true, 1), None, "this frame was not for bob");
        assert_eq!(show(100, false, 0), Some(61 * 4));
        assert_eq!(show(30, true, 0), None, "far too late");
    }

    #[test]
    fn a_stream_over_its_rate_is_cut_until_the_next_whole_picture() {
        let (mut server, _, alice, bob) = server_with_players();
        start(&mut server, alice);
        say(&mut server, bob, WATCH, &[2, 0, 1]);
        let session = server.screens.get_mut(&2).unwrap();
        session.ingress = Budget(Some((30.0, Instant::now())));
        server
            .handle_plugin_message(alice, &frame(1, true, 0, 1))
            .unwrap();
        server.config.screen_share_max_kbps = 500;
        let session = server.screens.get_mut(&2).unwrap();
        session.ingress = Budget(Some((-1e6, Instant::now())));
        session.key_requested = None;
        drain_outbox(&server);
        for index in [0, 1] {
            let message = frame(2, false, index, 2);
            server.handle_plugin_message(alice, &message).unwrap();
        }
        let sent = drain_outbox(&server);
        assert!(sent.iter().all(|(to, _)| *to == alice));
        assert_eq!(sent.len(), 1, "asked for a whole picture once");
        assert!(server.screens[&2].viewers[&3]);
    }

    #[test]
    fn broken_chunks_are_ignored() {
        let whole = &frame(1, true, 0, 1)[2..];
        assert!(Chunk::read(whole).is_some());
        for length in 0..whole.len() - 2 {
            assert!(Chunk::read(&whole[..length]).is_none(), "{length}");
        }
        let mut wrong = whole.to_vec();
        wrong[8] = 2;
        assert!(Chunk::read(&wrong).is_none(), "more pieces than its length");
    }
}
