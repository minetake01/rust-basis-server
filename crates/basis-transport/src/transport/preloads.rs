//! Objects that appear for everybody at once, and content players only download ahead: ports of C#
//! `BasisNetworkPreloadResourceManagement` and `BasisNetworkPredownloadManagement`.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const MESSAGE_ID: u16 = 68;
pub(super) const MESSAGE_NAME: &str = "basis.core.resource.predownload";

const OP_DONE: u8 = 0;
const OP_PROGRESS: u8 = 1;
const OP_CLOSED: u8 = 2;
const OP_STATUS: u8 = 3;
const OP_CANCEL: u8 = 4;

/// What a synchronized load replaces when it appears.
pub(super) const SWAP_WORLDS: u8 = 0;
pub(super) const SWAP_CLEAR_ALL: u8 = 1;
pub(super) const SWAP_KEEP_ALL: u8 = 2;

const SYNCHRONIZED_TIMEOUT: Duration = Duration::from_secs(300);
/// Who sends no status for this long is not waited for.
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const PREDOWNLOAD_LIFETIME: Duration = Duration::from_secs(900);
const MAX_PREDOWNLOADS: usize = 16;
const MAX_NAMED: usize = 16;
const TICK: Duration = Duration::from_millis(250);

type Players = BTreeSet<u16>;

/// An object that appears for everybody at once, when all have loaded it.
pub(super) struct SyncLoad {
    mode: u8,
    swap: u8,
    creator: String,
    requester: u16,
    started: Instant,
    /// Whether players have yet to be told how far it is.
    news: bool,
    /// When each was last heard of.
    pub(super) waiting: BTreeMap<u16, Instant>,
    ready: Players,
    failed: Players,
    skipped: Players,
}

impl SyncLoad {
    fn forget(&mut self, player: u16) -> bool {
        self.waiting.remove(&player).is_some()
            | self.ready.remove(&player)
            | self.failed.remove(&player)
            | self.skipped.remove(&player)
    }

    fn is_empty(&self) -> bool {
        self.waiting.is_empty()
            && self.ready.is_empty()
            && self.failed.is_empty()
            && self.skipped.is_empty()
    }

    fn progress(&self, id: &str) -> Vec<u8> {
        let waiting = self.waiting.keys().copied().collect();
        let lists = [&waiting, &self.failed, &self.skipped];
        progress(id, self.requester, self.ready.len(), lists)
    }
}

struct Predownload {
    resource: Resource,
    requester: u16,
    started: Instant,
    news: bool,
    pending: Players,
    ready: Players,
    failed: Players,
}

impl Predownload {
    fn forget(&mut self, player: u16) -> bool {
        self.pending.remove(&player) | self.ready.remove(&player) | self.failed.remove(&player)
    }

    fn progress(&self) -> Vec<u8> {
        let lists = [&self.pending, &self.failed, &Players::new()];
        progress(&self.resource.id, self.requester, self.ready.len(), lists)
    }
}

#[derive(Default)]
pub(super) struct Predownloads {
    sessions: Vec<Predownload>,
    /// Messages that go out with the next tick.
    news: Vec<Vec<u8>>,
    next_tick: Option<Instant>,
}

impl Predownloads {
    fn close(&mut self, index: usize) {
        let session = self.sessions.remove(index);
        self.news.push(notice(OP_CLOSED, &session.resource.id));
    }

    fn close_where(&mut self, done: impl Fn(&Predownload) -> bool) {
        for index in (0..self.sessions.len()).rev() {
            if done(&self.sessions[index]) {
                self.close(index);
            }
        }
    }

    fn find(&mut self, id: &str) -> Option<&mut Predownload> {
        self.sessions
            .iter_mut()
            .find(|session| session.resource.id == id)
    }

    /// The content is being loaded for real.
    pub(super) fn fulfil(&mut self, resource: &Resource) {
        let same = |other: &Resource| (other.mode, &other.url) == (resource.mode, &resource.url);
        if !resource.url.is_empty() {
            self.close_where(|session| same(&session.resource));
        }
    }
}

fn notice(op: u8, id: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u16(MESSAGE_ID);
    w.put_u8(op);
    w.put_string(id);
    w.into_vec()
}

/// `lists` are the players waited for, those who failed and those given up on.
fn progress(id: &str, requester: u16, ready: usize, lists: [&Players; 3]) -> Vec<u8> {
    let count = |players: usize| players.min(usize::from(u16::MAX)) as u16;
    let [waiting, failed, skipped] = lists;
    let mut w = Writer::new();
    w.put_bytes(&notice(OP_PROGRESS, id));
    w.put_u16(requester);
    w.put_u16(count(ready));
    w.put_u16(count(failed.len()));
    w.put_u16(count(ready + failed.len() + waiting.len()));
    w.put_u16(count(skipped.len()));
    for list in lists {
        w.put_u8(list.len().min(MAX_NAMED) as u8);
        for player in list.iter().take(MAX_NAMED) {
            w.put_u16(*player);
        }
    }
    w.into_vec()
}

impl Server {
    /// Starts waiting for everybody to load an object they have just been told of.
    pub(super) fn start_sync_load(&mut self, resource: &Resource, requester: u16, swap: u8) {
        let now = Instant::now();
        let load = SyncLoad {
            mode: resource.mode,
            swap,
            creator: resource.creator.clone(),
            requester,
            started: now,
            news: true,
            waiting: self.players().iter().map(|(id, _)| (*id, now)).collect(),
            ready: Players::new(),
            failed: Players::new(),
            skipped: Players::new(),
        };
        let nobody = load.waiting.is_empty();
        self.sync_loads.insert(resource.id.clone(), load);
        if nobody {
            self.finish_sync_load(&resource.id);
        }
    }

    /// A late joiner is waited for too, if the load is still running.
    pub(super) fn join_sync_load(&mut self, id: &str, player: u16) -> bool {
        let Some(load) = self.sync_loads.get_mut(id) else {
            return false;
        };
        load.forget(player);
        load.waiting.insert(player, Instant::now());
        load.news = true;
        true
    }

    pub(super) fn handle_preload_ready(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let (id, ready) = parse_preload_ready(payload)?;
        let player = self.peers[&from].id;
        if let Some(load) = self.sync_loads.get_mut(&id) {
            load.forget(player);
            let list = if ready {
                &mut load.ready
            } else {
                &mut load.failed
            };
            list.insert(player);
            load.news = true;
            if load.waiting.is_empty() {
                self.finish_sync_load(&id);
            }
        }
        Ok(())
    }

    pub(super) fn finish_sync_load(&mut self, id: &str) {
        let Some(mut load) = self.sync_loads.remove(id) else {
            return;
        };
        let late = std::mem::take(&mut load.waiting);
        load.skipped.extend(late.into_keys());
        self.predownloads.news.push(load.progress(id));
        self.predownloads.news.push(notice(OP_CLOSED, id));
        match load.swap {
            SWAP_CLEAR_ALL => {
                // Players cannot clear protected objects, and under the removal lock only theirs.
                let moderator = self.permissions.effective(&load.creator);
                let moderator = moderator.has(admin::PROTECTION);
                let removal_locked = self.config.content_removal_locked;
                let cleared = self.resource_ids(|other| {
                    let own = other.creator == load.creator;
                    other.id != id && (moderator || !other.admin_locked && (!removal_locked || own))
                });
                self.unload_all(&cleared);
            }
            SWAP_WORLDS if load.mode == 1 => {
                for world in self.resource_ids(|other| other.mode == 1 && other.id != id) {
                    self.cancel_sync_load(&world);
                    self.replace_resource(&world);
                }
            }
            _ => {}
        }
        let signal = build_spawn_preloaded(id, load.swap);
        self.broadcast_reliable_all(SPAWN_PRELOADED_CHANNEL, &signal);
    }

    /// The object goes away before it has appeared.
    pub(super) fn cancel_sync_load(&mut self, id: &str) {
        if self.sync_loads.remove(id).is_some() {
            self.predownloads.news.push(notice(OP_CLOSED, id));
        }
    }

    /// Tells everybody to download something without showing it.
    pub(super) fn start_predownload(&mut self, resource: Resource, requester: u16) {
        if resource.id.is_empty() {
            return;
        }
        let pending = self.players_subscribed_to(MESSAGE_ID);
        let downloads = &mut self.predownloads;
        downloads.close_where(|other| {
            let other = &other.resource;
            other.id == resource.id || (other.mode, &other.url) == (resource.mode, &resource.url)
        });
        while downloads.sessions.len() >= MAX_PREDOWNLOADS {
            downloads.close(0);
        }
        downloads.sessions.push(Predownload {
            resource,
            requester,
            started: Instant::now(),
            news: true,
            pending: pending.into_iter().collect(),
            ready: Players::new(),
            failed: Players::new(),
        });
    }

    pub(super) fn handle_predownload(&mut self, from: SocketAddr, body: &[u8]) {
        let player = self.peers[&from].id;
        let mut r = Reader::new(body);
        let (Ok(op), Ok(id)) = (r.get_u8(), r.get_string()) else {
            return;
        };
        match op {
            OP_STATUS => {
                if let Some(load) = self.sync_loads.get_mut(&id) {
                    if load.skipped.remove(&player) {
                        load.news = true;
                    } else if !load.waiting.contains_key(&player) {
                        return;
                    }
                    load.waiting.insert(player, Instant::now());
                }
            }
            OP_DONE => {
                let Ok(ready) = r.get_bool() else {
                    return;
                };
                if let Some(session) = self.predownloads.find(&id) {
                    if session.forget(player) {
                        let list = if ready {
                            &mut session.ready
                        } else {
                            &mut session.failed
                        };
                        list.insert(player);
                        session.news = true;
                    }
                }
            }
            OP_CANCEL => {
                let cancelled = self.cancel_download(from, &id);
                if !cancelled {
                    warn!("PredownloadManagement: Peer {player} could not cancel {id}, only an admin or the player who started it can");
                }
            }
            _ => {}
        }
    }

    fn cancel_download(&mut self, from: SocketAddr, id: &str) -> bool {
        let peer = &self.peers[&from];
        let moderator = self.may(from, admin::PROTECTION);
        let may = |creator: &str| {
            peer.verified
                && !peer.did.is_empty()
                && (!creator.is_empty() && peer.did == creator || moderator)
        };
        if let Some(load) = self.sync_loads.get(id) {
            let (allowed, mode) = (may(&load.creator), load.mode);
            if allowed {
                self.unload(id, mode);
            }
            return allowed;
        }
        let sessions = &self.predownloads.sessions;
        let index = sessions.iter().position(|other| other.resource.id == id);
        let Some(index) = index.filter(|index| may(&sessions[*index].resource.creator)) else {
            return false;
        };
        self.predownloads.news.push(notice(OP_CANCEL, id));
        self.predownloads.close(index);
        true
    }

    /// A player has said that they want to hear about downloads.
    pub(super) fn welcome_to_downloads(&mut self, player: u16) {
        for load in self.sync_loads.values_mut() {
            if let Some(heard) = load.waiting.get_mut(&player) {
                *heard = Instant::now();
            }
        }
        let Some(addr) = self.player(player) else {
            return;
        };
        let (mut replay, mut known) = (Vec::new(), Vec::new());
        for session in &mut self.predownloads.sessions {
            let lists = [&session.pending, &session.ready, &session.failed];
            if lists.iter().any(|list| list.contains(&player)) {
                known.push(session.progress());
            } else {
                session.pending.insert(player);
                session.news = true;
                replay.push(session.resource.build());
            }
        }
        for message in replay {
            self.send_reliable(addr, LOAD_RESOURCE_CHANNEL, &message);
        }
        for message in known {
            self.send_reliable(addr, PLUGIN_RELIABLE_CHANNEL, &message);
        }
    }

    pub(super) fn update_downloads(&mut self, now: Instant) {
        if self.predownloads.next_tick.is_some_and(|at| now < at) {
            return;
        }
        self.predownloads.next_tick = Some(now + TICK);
        self.update_sync_loads(now);
        let downloads = &mut self.predownloads;
        downloads
            .close_where(|session| now.duration_since(session.started) >= PREDOWNLOAD_LIFETIME);
        let mut news = std::mem::take(&mut downloads.news);
        for session in downloads.sessions.iter_mut().filter(|s| s.news) {
            session.news = false;
            news.push(session.progress());
        }
        if news.is_empty() {
            return;
        }
        for player in self.players_subscribed_to(MESSAGE_ID) {
            for message in &news {
                self.send_plugin(player, message);
            }
        }
    }

    fn update_sync_loads(&mut self, now: Instant) {
        if self.sync_loads.is_empty() {
            return;
        }
        let listening = self.players_subscribed_to(MESSAGE_ID);
        let mut done = Vec::new();
        for (id, load) in &mut self.sync_loads {
            if now.duration_since(load.started) >= SYNCHRONIZED_TIMEOUT {
                done.push(id.clone());
                continue;
            }
            let silent = |(player, heard): (&u16, &Instant)| {
                now.duration_since(*heard) >= STATUS_TIMEOUT && listening.contains(player)
            };
            let silent: Vec<u16> = load
                .waiting
                .iter()
                .filter(|entry| silent(*entry))
                .map(|(player, _)| *player)
                .collect();
            for player in silent {
                load.waiting.remove(&player);
                load.skipped.insert(player);
                load.news = true;
            }
            if load.waiting.is_empty() {
                done.push(id.clone());
            } else if std::mem::take(&mut load.news) {
                self.predownloads.news.push(load.progress(id));
            }
        }
        for id in done {
            self.finish_sync_load(&id);
        }
    }

    pub(super) fn leave_downloads(&mut self, player: u16) {
        let mut done = Vec::new();
        // With nobody left to appear for, a load just stops being synchronized. Finishing it
        // would remove the worlds that persist.
        self.sync_loads.retain(|id, load| {
            if load.forget(player) {
                load.news = true;
                if load.is_empty() {
                    return false;
                }
                if load.waiting.is_empty() {
                    done.push(id.clone());
                }
            }
            true
        });
        for id in done {
            self.finish_sync_load(&id);
        }
        for session in &mut self.predownloads.sessions {
            session.news |= session.forget(player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    const STRATEGY: u8 = 3;

    fn load(server: &mut Server, from: SocketAddr, id: &str, strategy: u8) {
        let request = Resource::by_server(id, "https://a/x", "", false, strategy);
        server.handle_load_resource(from, &request.build()).unwrap();
    }

    fn listeners() -> (Server, SocketAddr, SocketAddr, SocketAddr) {
        let (mut server, admin, alice, bob) = server_with_players();
        server.config.worlds_locked = false;
        for addr in [admin, alice] {
            subscribe(&mut server, addr);
        }
        (server, admin, alice, bob)
    }

    fn subscribe(server: &mut Server, addr: SocketAddr) {
        let mut w = Writer::new();
        w.put_u8(REGISTRY_SUB_SUBSCRIBE);
        w.put_u16(1);
        w.put_u16(MESSAGE_ID);
        server.handle_registry(addr, w.as_slice());
    }

    fn say(server: &mut Server, from: SocketAddr, op: u8, id: &str, ready: Option<bool>) {
        let mut w = Writer::new();
        w.put_bytes(&notice(op, id));
        if let Some(ready) = ready {
            w.put_bool(ready);
        }
        server.handle_plugin_message(from, w.as_slice()).unwrap();
    }

    fn news(server: &mut Server, to: SocketAddr, at: Instant) -> Vec<Vec<u8>> {
        drain_outbox(server);
        server.update_downloads(at);
        sent_on(server, to, PLUGIN_RELIABLE_CHANNEL)
    }

    fn set(players: &[u16]) -> Players {
        players.iter().copied().collect()
    }

    #[test]
    fn progress_reaches_those_who_want_it() {
        let (mut server, admin, alice, bob) = listeners();
        let start = Instant::now();
        load(&mut server, alice, "d", STRATEGY);
        let told = news(&mut server, admin, start);
        let none = Players::new();
        assert_eq!(
            told,
            [progress("d", 2, 0, [&set(&[1, 2]), &none, &none])],
            "bob does not listen"
        );
        say(&mut server, admin, OP_DONE, "d", Some(true));
        say(&mut server, alice, OP_DONE, "d", Some(false));
        say(&mut server, bob, OP_DONE, "d", Some(true));
        let told = news(&mut server, alice, start + TICK);
        assert_eq!(told, [progress("d", 2, 1, [&none, &set(&[2]), &none])]);
        assert!(news(&mut server, bob, start + TICK * 2).is_empty());
        subscribe(&mut server, bob);
        let replay = sent_on(&server, bob, LOAD_RESOURCE_CHANNEL);
        assert_eq!(replay.len(), 1, "who starts listening gets the download");
        load(&mut server, bob, "w", 0);
        let told = news(&mut server, bob, start + TICK * 3);
        assert_eq!(told, [notice(OP_CLOSED, "d")], "it is loaded now");
    }

    #[test]
    fn only_the_creator_or_a_moderator_cancels() {
        let (mut server, admin, alice, bob) = listeners();
        let start = Instant::now();
        for (strategy, canceller) in [(STRATEGY, alice), (STRATEGY, admin), (2, admin)] {
            load(&mut server, alice, "d", strategy);
            say(&mut server, bob, OP_CANCEL, "d", None);
            let running =
                |server: &Server| server.sync_loads.len() + server.predownloads.sessions.len();
            assert_eq!(running(&server), 1);
            say(&mut server, canceller, OP_CANCEL, "d", None);
            assert_eq!(running(&server), 0);
            let told = news(&mut server, admin, start + Duration::from_secs(1));
            let expected = match strategy {
                2 => vec![notice(OP_CLOSED, "d")],
                _ => vec![notice(OP_CANCEL, "d"), notice(OP_CLOSED, "d")],
            };
            assert_eq!(told, expected);
            server.predownloads.next_tick = None;
        }
    }

    #[test]
    fn the_silent_are_not_waited_for() {
        let (mut server, admin, alice, bob) = listeners();
        let start = Instant::now();
        load(&mut server, alice, "s", 2);
        let ready = {
            let mut w = Writer::new();
            w.put_string("s");
            w.put_bool(true);
            w.into_vec()
        };
        server.handle_preload_ready(bob, &ready).unwrap();
        // Status from alice only.
        server
            .sync_loads
            .get_mut("s")
            .unwrap()
            .waiting
            .insert(2, start + STATUS_TIMEOUT);
        let late = start + STATUS_TIMEOUT + Duration::from_secs(1);
        let told = news(&mut server, admin, late);
        let expected = progress("s", 2, 1, [&set(&[2]), &Players::new(), &set(&[1])]);
        assert_eq!(told, [expected]);
        say(&mut server, admin, OP_STATUS, "s", None);
        assert!(
            server.sync_loads["s"].waiting.contains_key(&1),
            "back again"
        );
        server.handle_preload_ready(alice, &ready).unwrap();
        server.handle_preload_ready(admin, &ready).unwrap();
        assert!(server.sync_loads.is_empty());
        assert_eq!(sent_on(&server, bob, SPAWN_PRELOADED_CHANNEL).len(), 1);
    }

    #[test]
    fn few_downloads_run_at_once_and_not_forever() {
        let (mut server, _, alice, _) = listeners();
        for number in 0..20 {
            let id = format!("d{number}");
            let mut request = Resource::by_server(&id, &id, "", false, STRATEGY);
            request.mode = 1;
            server
                .handle_load_resource(alice, &request.build())
                .unwrap();
        }
        assert_eq!(server.predownloads.sessions.len(), MAX_PREDOWNLOADS);
        assert_eq!(server.predownloads.sessions[0].resource.id, "d4");
        server.update_downloads(Instant::now() + PREDOWNLOAD_LIFETIME);
        assert!(server.predownloads.sessions.is_empty());
    }
}
