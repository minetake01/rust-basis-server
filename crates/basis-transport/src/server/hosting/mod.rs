//! Requests about avatars from players' own disks: a port of C# `BasisAvatarHostRelay`.

pub(super) mod ledger;

use super::*;
use ledger::{self as hosting, Id, Limits, CHUNK_BYTES};

const OFFER: u8 = 0;
const WITHDRAW: u8 = 1;
const REQUEST: u8 = 2;
const OWNER_CHUNK: u8 = 3;
const OWNER_FAILED: u8 = 4;
const ASK_SHARE: u8 = 5;
const SHARE_ANSWER: u8 = 6;
const SHARE_ASKED: u8 = 14;
const SHARE_ANSWERED: u8 = 15;
const USE_DIRECT: u8 = 16;
/// The player can also serve or fetch over a direct connection.
const FLAG_DIRECT: u8 = 1;

const MAX_URL: usize = 2048;
const MAX_ASKS: usize = 8;
const ASK_TIMEOUT: Duration = Duration::from_secs(180);
/// Clients before this do not know the question.
const SHARE_ASK_VERSION: u16 = 59;
/// Packets waiting for a player before a stream to them pauses.
const MAX_QUEUED: usize = 512;

#[derive(Default)]
pub(super) struct Hosting {
    pub ledger: hosting::Hosting,
    /// Players who can hand over avatars directly.
    pub direct: HashSet<u16>,
    /// Open requests for an avatar: who asks, whom, and for which one.
    pub asks: HashMap<(u16, u16, String), Instant>,
}

fn read_id(r: &mut Reader<'_>) -> Result<Id, String> {
    let mut id = Id::default();
    id.copy_from_slice(r.get_bytes(16)?);
    Ok(id)
}

impl Server {
    fn hosting_limits(&self) -> Limits {
        let c = &self.config;
        Limits::new(c.avatar_host_max_megabytes, c.avatar_host_cache_megabytes)
    }

    fn may_despite(&self, locked: bool, player: u16) -> bool {
        !self.is_locked_for(locked, player, nodes::GLOBAL_LOCK)
    }

    fn may_host(&self, player: u16) -> bool {
        self.may_despite(self.config.avatar_hosting_locked, player)
    }

    pub(super) fn handle_hosting(&mut self, from: u16, body: &[u8]) {
        // What cannot be read is ignored.
        let _ = self.answer_hosting(from, body);
        self.flush_hosting();
    }

    fn answer_hosting(&mut self, from: u16, body: &[u8]) -> Result<(), String> {
        let mut limits = self.hosting_limits();
        let mut r = Reader::new(body);
        match r.get_u8()? {
            OFFER => {
                let (id, length) = (read_id(&mut r)?, r.get_i64()?);
                limits.enabled &= self.may_host(from);
                if r.get_u8().is_ok_and(|flags| flags & FLAG_DIRECT != 0) {
                    self.hosting.direct.insert(from);
                }
                self.hosting.ledger.offer(from, id, length, &limits);
            }
            WITHDRAW => {
                let id = read_id(&mut r)?;
                self.hosting.ledger.withdraw(from, &id, hosting::OWNER_LEFT);
            }
            REQUEST => {
                let request_id = r.get_u32()?;
                let range = (read_id(&mut r)?, r.get_i64()?, r.get_i32()?);
                let direct = r.get_u8().is_ok_and(|flags| flags & FLAG_DIRECT != 0);
                let sized = limits.enabled && i64::from(range.2) <= limits.range_bytes;
                let reachable = |owner: u16| {
                    self.hosting.direct.contains(&owner) && self.p2p.is_offloaded(from, owner)
                };
                let owner = self.hosting.ledger.direct_owner(from, range, reachable);
                if let Some(owner) = owner.filter(|_| direct && sized) {
                    let mut w = hosting::message(USE_DIRECT);
                    w.put_u32(request_id);
                    w.put_u16(owner);
                    self.send_plugin(from, w.as_slice());
                } else {
                    self.hosting
                        .ledger
                        .request(from, request_id, range, &limits);
                }
            }
            OWNER_CHUNK => {
                let (fetch, offset, count) = (r.get_u32()?, r.get_i32()?, r.get_i32()?);
                let count = usize::try_from(count).unwrap_or(0);
                if count == 0 || count > CHUNK_BYTES || count > r.remaining() {
                    self.hosting.ledger.owner_failed(from, fetch);
                } else {
                    let data = r.get_bytes(count)?;
                    let cache = limits.cache_bytes;
                    self.hosting
                        .ledger
                        .owner_chunk(from, fetch, offset, data, cache);
                }
            }
            OWNER_FAILED => self.hosting.ledger.owner_failed(from, r.get_u32()?),
            ASK_SHARE => {
                let (owner, url) = (r.get_u16()?, r.get_string()?);
                let length = url.encode_utf16().count();
                let peer = self.player(owner).filter(|_| owner != from);
                let Some(peer) = peer.filter(|_| (1..=MAX_URL).contains(&length)) else {
                    return Ok(());
                };
                let may_ask = self.may_despite(self.config.avatar_share_requests_locked, from);
                let understood = peer.version >= SHARE_ASK_VERSION;
                if !limits.enabled || !may_ask || !self.may_host(owner) || !understood {
                    self.answer_share(from, owner, &url, None);
                } else if self.remember_ask(from, owner, &url) {
                    let mut w = hosting::message(SHARE_ASKED);
                    w.put_u16(from);
                    w.put_string(&url);
                    self.send_plugin(owner, w.as_slice());
                }
            }
            SHARE_ANSWER => {
                let (requester, url) = (r.get_u16()?, r.get_string()?);
                let accepted = r.get_bool()?;
                let avatar = if accepted {
                    Some((read_id(&mut r)?, r.get_bool()?))
                } else {
                    None
                };
                let asked = self.hosting.asks.remove(&(requester, from, url.clone()));
                if asked.is_some_and(|at| at.elapsed() <= ASK_TIMEOUT) {
                    let offered =
                        avatar.filter(|(id, _)| self.hosting.ledger.is_offered_by(from, id));
                    self.answer_share(requester, from, &url, offered);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `false` if the player has too many open questions, or asks this again.
    fn remember_ask(&mut self, requester: u16, owner: u16, url: &str) -> bool {
        self.hosting
            .asks
            .retain(|_, at| at.elapsed() <= ASK_TIMEOUT);
        let key = (requester, owner, url.to_string());
        let open = self.hosting.asks.keys().filter(|ask| ask.0 == requester);
        if open.count() >= MAX_ASKS || self.hosting.asks.contains_key(&key) {
            return false;
        }
        self.hosting.asks.insert(key, Instant::now());
        true
    }

    /// `avatar` is its id and whether it is a VRM file; `None` means no.
    fn answer_share(&mut self, to: u16, owner: u16, url: &str, avatar: Option<(Id, bool)>) {
        let mut w = hosting::message(SHARE_ANSWERED);
        w.put_u16(owner);
        w.put_string(url);
        w.put_bool(avatar.is_some());
        if let Some((id, vrm)) = avatar {
            w.put_bytes(&id);
            w.put_bool(vrm);
        }
        self.send_plugin(to, w.as_slice());
    }

    /// Takes back what may no longer be offered after a setting changed.
    pub(super) fn apply_hosting_limits(&mut self) {
        let limits = self.hosting_limits();
        for owner in self.hosting.ledger.owners() {
            if !limits.enabled || !self.may_host(owner) {
                self.hosting.ledger.withdraw_all(owner, hosting::DISABLED);
            }
        }
        self.hosting.ledger.trim(limits.cache_bytes);
        self.flush_hosting();
    }

    pub(super) fn leave_hosting(&mut self, player: u16) {
        self.hosting.direct.remove(&player);
        self.hosting.ledger.remove_peer(player);
        self.hosting
            .asks
            .retain(|(requester, owner, _), _| *requester != player && *owner != player);
        self.flush_hosting();
    }

    /// Sends what is ready, as fast as each player takes it.
    pub(super) fn flush_hosting(&mut self) {
        for (player, message) in self.hosting.ledger.take_out() {
            self.send_plugin(player, &message);
        }
        loop {
            let players = self.players().into_iter();
            let waiting = |id| {
                self.net
                    .waiting(id, PLUGIN_RELIABLE_CHANNEL, RELIABLE_ORDERED)
            };
            let free: HashSet<u16> = players.filter(|id| waiting(*id) < MAX_QUEUED).collect();
            let pieces = self.hosting.ledger.pump(|player| free.contains(&player));
            if pieces.is_empty() {
                return;
            }
            for (player, message) in pieces {
                self.send_plugin(player, &message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    const ID: Id = [7; 16];

    fn say(server: &mut Server, from: u16, op: u8, body: impl Fn(&mut Writer)) {
        let mut w = hosting::message(op);
        body(&mut w);
        drain_outbox(server);
        server.handle_plugin_message(from, w.as_slice()).unwrap();
    }

    fn heard(server: &Server, to: u16) -> Vec<Vec<u8>> {
        sent_on(server, to, PLUGIN_RELIABLE_CHANNEL)
    }

    fn offer(server: &mut Server, from: u16) -> bool {
        say(server, from, OFFER, |w| {
            w.put_bytes(&ID);
            w.put_i64(1000);
            w.put_u8(FLAG_DIRECT);
        });
        heard(server, from)[0][19] == 1
    }

    #[test]
    fn hosting_can_be_locked_for_players() {
        let (mut server, admin, alice, _) = server_with_players();
        assert!(offer(&mut server, alice));
        server.config.avatar_hosting_locked = true;
        server.apply_hosting_limits();
        assert!(!server.hosting.ledger.is_offered_by(2, &ID));
        assert!(!offer(&mut server, alice));
        assert!(offer(&mut server, admin));
    }

    #[test]
    fn pieces_travel_from_owner_to_requester() {
        let (mut server, _, alice, bob) = server_with_players();
        offer(&mut server, alice);
        say(&mut server, bob, REQUEST, |w| {
            w.put_u32(5);
            w.put_bytes(&ID);
            w.put_i64(0);
            w.put_i32(3);
        });
        let fetch = &heard(&server, alice)[0];
        assert_eq!(fetch[2], 11);
        say(&mut server, alice, OWNER_CHUNK, |w| {
            w.put_u32(1);
            w.put_i32(0);
            w.put_i32(3);
            w.put_bytes(&[1, 2, 3]);
        });
        let piece = [64, 0, 12, 5, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 1, 2, 3];
        assert_eq!(heard(&server, bob), [piece]);
    }

    #[test]
    fn owners_are_asked_once_and_only_what_they_offer_is_passed_on() {
        let (mut server, _, alice, bob) = server_with_players();
        server.peers.get_mut(&alice).unwrap().version = SHARE_ASK_VERSION;
        let ask = |server: &mut Server| {
            say(server, bob, ASK_SHARE, |w| {
                w.put_u16(2);
                w.put_string("u");
            });
        };
        let answer = |server: &mut Server| {
            say(server, alice, SHARE_ANSWER, |w| {
                w.put_u16(3);
                w.put_string("u");
                w.put_bool(true);
                w.put_bytes(&ID);
                w.put_bool(true);
            });
            heard(server, bob)
        };
        ask(&mut server);
        assert_eq!(heard(&server, alice)[0][2..5], [SHARE_ASKED, 3, 0]);
        ask(&mut server);
        assert!(drain_outbox(&server).is_empty(), "already asked");
        assert_eq!(answer(&mut server)[0].last(), Some(&0), "not offered");
        offer(&mut server, alice);
        ask(&mut server);
        assert_eq!(answer(&mut server)[0].last(), Some(&1));
        assert!(answer(&mut server).is_empty(), "nobody asked");
        server.config.avatar_share_requests_locked = true;
        ask(&mut server);
        assert_eq!(heard(&server, bob)[0].last(), Some(&0));
    }
}
