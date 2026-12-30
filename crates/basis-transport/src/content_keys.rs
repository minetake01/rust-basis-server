//! `basis.contentkeys` relay, a port of the peer-to-peer part of C# `BasisContentKeyLedger`.
//! Keys stay sealed end to end; the server only tracks who holds which commit and forwards.

use basis_wire::wire::{Reader, WireResult, Writer};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

pub const MESSAGE_NAME: &str = "basis.contentkeys";
pub const MESSAGE_ID: u16 = 64;
const SERVER_ORIGIN: u16 = u16::MAX;
const MARKER_PREFIX: &str = "\u{1}basis-keyreq-v1:";

const OP_OWN: u8 = 0;
const OP_HAVE: u8 = 1;
const OP_DROP: u8 = 2;
const OP_REQUEST: u8 = 3;
const OP_GRANT: u8 = 4;
const OP_DENY: u8 = 5;
const OP_BAD: u8 = 6;

const UNKNOWN: u8 = 1;
const OWNER_LEFT: u8 = 2;
const BUSY: u8 = 3;
const UNAVAILABLE: u8 = 4;

const MAX_INFLIGHT_PER_HOLDER: usize = 8;
const MAX_PENDING_PER_REQUESTER: usize = 256;
const MAX_LIVE: usize = 8192;
const MAX_OWNED_PER_PEER: usize = 1024;
const MAX_HELD_PER_PEER: usize = 4096;
const MAX_TRIES: usize = 4;
const MAX_SEALED: usize = 2 + 64 * 48 + 16;
const TIMEOUT: Duration = Duration::from_secs(30);
const TICK_INTERVAL: Duration = Duration::from_millis(250);

type Id = [u8; 16];
/// Outgoing `(peer id, message)`; the message already starts with [`MESSAGE_ID`].
pub type Outbox = Vec<(u16, Vec<u8>)>;

struct Owner {
    commit: Id,
    departed: bool,
}

struct Ask {
    requester: u16,
    request_id: u32,
    origin: u16,
    content: Id,
    public: [u8; 32],
    /// Assigned holder and the commit it was asked for.
    holder: Option<(u16, Id)>,
    tried: Vec<u16>,
    started: Instant,
}

#[derive(Default)]
pub struct ContentKeys {
    owners: HashMap<(u16, Id), Owner>,
    holders: HashMap<Id, Vec<u16>>,
    asks: VecDeque<Ask>,
    /// Grants each requester received, so only a real recipient can report a bad holder.
    recent: HashMap<u16, VecDeque<(Id, u16)>>,
    rejected: HashSet<(Id, u16)>,
    last_tick: Option<Instant>,
    /// Asks that may have become assignable since the last pump. `handle` only
    /// pumps these; the periodic `tick` still pumps everything.
    dirty: HashSet<(u16, u32)>,
}

fn take<const N: usize>(r: &mut Reader<'_>) -> WireResult<[u8; N]> {
    let mut out = [0; N];
    out.copy_from_slice(r.get_bytes(N)?);
    Ok(out)
}

fn message(op: u8) -> Writer {
    let mut w = Writer::new();
    w.put_u16(MESSAGE_ID);
    w.put_u8(op);
    w
}

fn deny(out: &mut Outbox, requester: u16, request_id: u32, reason: u8) {
    let mut w = message(OP_DENY);
    w.put_u32(request_id);
    w.put_u8(reason);
    out.push((requester, w.into_vec()));
}

/// Writes the loader's peer id into an origin-less key request marker (C# `StampFromPeer`).
pub fn stamp_load_resource(payload: &[u8], peer_id: u16) -> Vec<u8> {
    let parse = || -> WireResult<Option<Vec<u8>>> {
        let mut r = Reader::new(payload);
        let mode = r.get_u8()?;
        let id = r.get_string()?;
        let password = r.get_string()?;
        let Some(rest) = password.strip_prefix(MARKER_PREFIX) else {
            return Ok(None);
        };
        if !rest.is_empty() && !rest.starts_with('/') {
            return Ok(None);
        }
        let mut w = Writer::new();
        w.put_u8(mode);
        w.put_string(&id);
        w.put_string(&format!("{MARKER_PREFIX}{peer_id}{rest}"));
        w.put_bytes(r.get_bytes(r.remaining())?);
        Ok(Some(w.into_vec()))
    };
    parse().ok().flatten().unwrap_or_else(|| payload.to_vec())
}

impl ContentKeys {
    /// Handles one client message (without the leading plugin id).
    pub fn handle(
        &mut self,
        peer: u16,
        data: &[u8],
        connected: &HashSet<u16>,
        now: Instant,
    ) -> Outbox {
        let mut out = Outbox::new();
        // Malformed messages are dropped, as in the C# relay.
        let _ = self.dispatch(peer, data, connected, now, &mut out);
        if matches!(data.first(), Some(&(OP_OWN | OP_HAVE | OP_GRANT | OP_DENY))) {
            self.mark_waiting_for(peer);
        }
        let dirty = std::mem::take(&mut self.dirty);
        self.pump(&mut out, Some(&dirty));
        out
    }

    fn dispatch(
        &mut self,
        peer: u16,
        data: &[u8],
        connected: &HashSet<u16>,
        now: Instant,
        out: &mut Outbox,
    ) -> WireResult<()> {
        let mut r = Reader::new(data);
        match r.get_u8()? {
            OP_OWN => {
                let (content, commit) = (take::<16>(&mut r)?, take::<16>(&mut r)?);
                let owned = self.owners.keys().filter(|(p, _)| *p == peer).count();
                match self.owners.get_mut(&(peer, content)) {
                    Some(owner) if owner.departed => return Ok(()),
                    Some(owner) => owner.commit = commit,
                    None if owned >= MAX_OWNED_PER_PEER => return Ok(()),
                    None => {
                        let owner = Owner {
                            commit,
                            departed: false,
                        };
                        self.owners.insert((peer, content), owner);
                    }
                }
                self.rejected.remove(&(commit, peer));
                self.add_holder(commit, peer);
                for ask in &self.asks {
                    if ask.origin == peer && ask.content == content && ask.holder.is_none() {
                        self.dirty.insert((ask.requester, ask.request_id));
                    }
                }
            }
            OP_HAVE => {
                let commit = take::<16>(&mut r)?;
                if self.holders.contains_key(&commit) && !self.rejected.contains(&(commit, peer)) {
                    self.add_holder(commit, peer);
                }
            }
            OP_DROP => {
                let commit = take::<16>(&mut r)?;
                if !self.is_owner(commit, peer) {
                    self.remove_holder(commit, peer, out);
                }
            }
            OP_REQUEST => {
                let request_id = r.get_u32()?;
                let origin = r.get_u16()?;
                let content = take::<16>(&mut r)?;
                let public = take::<32>(&mut r)?;
                if self.find(peer, request_id).is_some() {
                    return Ok(());
                }
                let pending = self.asks.iter().filter(|a| a.requester == peer).count();
                if pending >= MAX_PENDING_PER_REQUESTER || self.asks.len() >= MAX_LIVE {
                    deny(out, peer, request_id, BUSY);
                    return Ok(());
                }
                if !self.owners.contains_key(&(origin, content)) {
                    // Server-held keys are not implemented: see README.
                    if origin == SERVER_ORIGIN {
                        deny(out, peer, request_id, UNKNOWN);
                        return Ok(());
                    }
                    if origin == peer || !connected.contains(&origin) {
                        deny(out, peer, request_id, OWNER_LEFT);
                        return Ok(());
                    }
                }
                self.dirty.insert((peer, request_id));
                self.asks.push_back(Ask {
                    requester: peer,
                    request_id,
                    origin,
                    content,
                    public,
                    holder: None,
                    tried: Vec::new(),
                    started: now,
                });
            }
            OP_GRANT => {
                let requester = r.get_u16()?;
                let request_id = r.get_u32()?;
                let public = take::<32>(&mut r)?;
                let nonce = take::<12>(&mut r)?;
                let count = usize::from(r.get_u16()?);
                let Some(index) = self.find(requester, request_id) else {
                    return Ok(());
                };
                let Some((holder, commit)) = self.asks[index].holder else {
                    return Ok(());
                };
                if holder != peer {
                    return Ok(());
                }
                if count <= 16 || count > MAX_SEALED || count > r.remaining() {
                    self.retry(index, peer, out);
                    return Ok(());
                }
                let sealed = r.get_bytes(count)?;
                self.asks.remove(index);
                let recent = self.recent.entry(requester).or_default();
                recent.push_back((commit, peer));
                if recent.len() > 64 {
                    recent.pop_front();
                }
                let mut w = message(OP_GRANT);
                w.put_u16(peer);
                w.put_u32(request_id);
                w.put_bytes(&commit);
                w.put_bytes(&public);
                w.put_bytes(&nonce);
                w.put_u16(count as u16);
                w.put_bytes(sealed);
                out.push((requester, w.into_vec()));
            }
            OP_DENY => {
                let requester = r.get_u16()?;
                let request_id = r.get_u32()?;
                let reason = r.get_u8()?;
                let Some(index) = self.find(requester, request_id) else {
                    return Ok(());
                };
                let Some((holder, commit)) = self.asks[index].holder else {
                    return Ok(());
                };
                if holder != peer {
                    return Ok(());
                }
                self.retry(index, peer, out);
                if reason == UNKNOWN && !self.is_owner(commit, peer) {
                    self.remove_holder(commit, peer, out);
                }
            }
            OP_BAD => {
                let holder = r.get_u16()?;
                let commit = take::<16>(&mut r)?;
                let received = self
                    .recent
                    .get(&peer)
                    .is_some_and(|list| list.contains(&(commit, holder)));
                if received && !self.is_owner(commit, holder) {
                    self.rejected.insert((commit, holder));
                    self.remove_holder(commit, holder, out);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn remove_peer(&mut self, peer: u16) -> Outbox {
        let mut out = Outbox::new();
        self.asks.retain(|a| a.requester != peer);
        self.recent.remove(&peer);
        self.rejected.retain(|(_, p)| *p != peer);
        for ((origin, _), owner) in &mut self.owners {
            owner.departed |= *origin == peer;
        }
        // Requests waiting on an announcement this peer never made.
        let owners = &self.owners;
        self.asks.retain(|a| {
            let orphaned = a.origin == peer && !owners.contains_key(&(a.origin, a.content));
            if orphaned {
                deny(&mut out, a.requester, a.request_id, OWNER_LEFT);
            }
            !orphaned
        });
        for index in (0..self.asks.len()).rev() {
            if self.asks[index].holder.is_some_and(|(p, _)| p == peer) {
                self.retry(index, peer, &mut out);
            }
        }
        let held: Vec<Id> = self.holders.keys().copied().collect();
        for commit in held {
            self.remove_holder(commit, peer, &mut out);
        }
        self.pump(&mut out, None);
        out
    }

    pub fn tick(&mut self, now: Instant) -> Outbox {
        let mut out = Outbox::new();
        if self
            .last_tick
            .is_some_and(|last| now.duration_since(last) < TICK_INTERVAL)
        {
            return out;
        }
        self.last_tick = Some(now);
        self.asks.retain(|a| {
            let expired = now.duration_since(a.started) > TIMEOUT;
            if expired {
                deny(&mut out, a.requester, a.request_id, UNAVAILABLE);
            }
            !expired
        });
        self.pump(&mut out, None);
        out
    }

    fn find(&self, requester: u16, request_id: u32) -> Option<usize> {
        self.asks
            .iter()
            .position(|a| a.requester == requester && a.request_id == request_id)
    }

    fn commit_of(&self, ask: &Ask) -> Option<Id> {
        self.owners
            .get(&(ask.origin, ask.content))
            .map(|o| o.commit)
    }

    fn is_owner(&self, commit: Id, peer: u16) -> bool {
        self.owners
            .iter()
            .any(|((p, _), o)| *p == peer && !o.departed && o.commit == commit)
    }

    fn add_holder(&mut self, commit: Id, peer: u16) {
        let held = self.holders.values().filter(|h| h.contains(&peer)).count();
        if held >= MAX_HELD_PER_PEER {
            return;
        }
        let list = self.holders.entry(commit).or_default();
        if !list.contains(&peer) {
            list.push(peer);
        }
    }

    fn remove_holder(&mut self, commit: Id, peer: u16, out: &mut Outbox) {
        let Some(list) = self.holders.get_mut(&commit) else {
            return;
        };
        list.retain(|p| *p != peer);
        if !list.is_empty() {
            return;
        }
        self.holders.remove(&commit);
        let owners = &self.owners;
        self.asks.retain(|a| {
            let lost = owners
                .get(&(a.origin, a.content))
                .is_some_and(|o| o.commit == commit);
            if lost {
                deny(out, a.requester, a.request_id, OWNER_LEFT);
            }
            !lost
        });
        self.owners
            .retain(|_, o| !(o.departed && o.commit == commit));
    }

    fn retry(&mut self, index: usize, failed: u16, out: &mut Outbox) {
        let ask = &mut self.asks[index];
        ask.holder = None;
        self.dirty.insert((ask.requester, ask.request_id));
        ask.tried.push(failed);
        if ask.tried.len() >= MAX_TRIES {
            deny(out, ask.requester, ask.request_id, UNAVAILABLE);
            self.asks.remove(index);
        }
    }

    /// Marks the oldest waiting asks `holder` can serve, one per free slot (C# `PumpFreed`).
    /// Marking more would only make `pump` re-check asks that still have to wait.
    fn mark_waiting_for(&mut self, holder: u16) {
        let assigned = |a: &&Ask| a.holder.is_some_and(|(p, _)| p == holder);
        let inflight = self.asks.iter().filter(assigned).count();
        let free = MAX_INFLIGHT_PER_HOLDER.saturating_sub(inflight);
        if free == 0 {
            return;
        }
        let mut holds: HashMap<Id, bool> = HashMap::new();
        let waiting: Vec<(u16, u32)> = self
            .asks
            .iter()
            .filter(|a| a.holder.is_none() && a.requester != holder && !a.tried.contains(&holder))
            .filter(|a| {
                self.commit_of(a).is_some_and(|commit| {
                    *holds.entry(commit).or_insert_with(|| {
                        self.holders
                            .get(&commit)
                            .is_some_and(|list| list.contains(&holder))
                    })
                })
            })
            .take(free)
            .map(|a| (a.requester, a.request_id))
            .collect();
        self.dirty.extend(waiting);
    }

    /// Assigns unassigned requests to the least loaded eligible holder. With
    /// `only`, restricts assignment to those asks (the ones a message may have
    /// unblocked); load accounting still covers every assigned ask.
    fn pump(&mut self, out: &mut Outbox, only: Option<&HashSet<(u16, u32)>>) {
        let mut load: HashMap<u16, usize> = HashMap::new();
        for (holder, _) in self.asks.iter().filter_map(|a| a.holder) {
            *load.entry(holder).or_default() += 1;
        }
        let mut index = 0;
        while index < self.asks.len() {
            let ask = &self.asks[index];
            if only.is_some_and(|only| !only.contains(&(ask.requester, ask.request_id))) {
                index += 1;
                continue;
            }
            let commit = match self.commit_of(ask) {
                Some(commit) if ask.holder.is_none() => commit,
                _ => {
                    index += 1;
                    continue;
                }
            };
            let eligible: Vec<u16> = self
                .holders
                .get(&commit)
                .into_iter()
                .flatten()
                .copied()
                .filter(|p| *p != ask.requester && !ask.tried.contains(p))
                .collect();
            if eligible.is_empty() {
                let reason = if ask.tried.is_empty() {
                    OWNER_LEFT
                } else {
                    UNAVAILABLE
                };
                deny(out, ask.requester, ask.request_id, reason);
                self.asks.remove(index);
                continue;
            }
            // Least loaded, ties broken at random so a silent holder is not picked forever.
            let load_of = |p: &u16| load.get(p).copied().unwrap_or(0);
            let lowest = eligible.iter().map(load_of).min().unwrap_or(0);
            let best: Vec<u16> = eligible
                .into_iter()
                .filter(|p| load_of(p) == lowest && lowest < MAX_INFLIGHT_PER_HOLDER)
                .collect();
            if !best.is_empty() {
                let holder = best[rand::random::<u32>() as usize % best.len()];
                let mut w = message(OP_REQUEST);
                w.put_u16(ask.requester);
                w.put_u32(ask.request_id);
                w.put_bytes(&commit);
                w.put_bytes(&ask.public);
                out.push((holder, w.into_vec()));
                *load.entry(holder).or_default() += 1;
                self.asks[index].holder = Some((holder, commit));
            }
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTENT: Id = [1; 16];
    const COMMIT: Id = [2; 16];

    fn own() -> Vec<u8> {
        [&[OP_OWN][..], &CONTENT, &COMMIT].concat()
    }

    fn request(origin: u16) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(OP_REQUEST);
        w.put_u32(7);
        w.put_u16(origin);
        w.put_bytes(&CONTENT);
        w.put_bytes(&[3; 32]);
        w.into_vec()
    }

    fn peers() -> HashSet<u16> {
        [1, 2, 3].into()
    }

    #[test]
    fn request_waits_for_owner_then_grant_is_relayed() {
        let (mut keys, now) = (ContentKeys::default(), Instant::now());
        assert!(keys.handle(2, &request(1), &peers(), now).is_empty());
        let forwarded = keys.handle(1, &own(), &peers(), now);
        assert_eq!(forwarded[0].0, 1);
        assert_eq!(forwarded[0].1[..3], [64, 0, OP_REQUEST]);
        let mut grant = Writer::new();
        grant.put_u8(OP_GRANT);
        grant.put_u16(2);
        grant.put_u32(7);
        grant.put_bytes(&[4; 32]);
        grant.put_bytes(&[5; 12]);
        grant.put_u16(20);
        grant.put_bytes(&[6; 20]);
        let relayed = keys.handle(1, &grant.into_vec(), &peers(), now);
        assert_eq!(relayed[0].0, 2);
        assert_eq!(relayed[0].1.len(), 2 + 1 + 2 + 4 + 16 + 32 + 12 + 2 + 20);
    }

    #[test]
    fn departures_and_timeouts_deny_the_requester() {
        let (mut keys, now) = (ContentKeys::default(), Instant::now());
        keys.handle(1, &own(), &peers(), now);
        keys.handle(2, &request(1), &peers(), now);
        assert_eq!(keys.remove_peer(1)[0].1[2..], [OP_DENY, 7, 0, 0, 0, 2]);
        keys.handle(2, &request(3), &peers(), now);
        let out = keys.tick(now + TIMEOUT + Duration::from_secs(1));
        assert_eq!(out[0].1.last(), Some(&UNAVAILABLE));
    }

    #[test]
    fn grant_keeps_the_commit_the_holder_was_asked_for() {
        let (mut keys, now) = (ContentKeys::default(), Instant::now());
        keys.handle(1, &own(), &peers(), now);
        keys.handle(2, &request(1), &peers(), now);
        let newer = [&[OP_OWN][..], &CONTENT, &[9; 16]].concat();
        keys.handle(1, &newer, &peers(), now);
        let mut grant = Writer::new();
        grant.put_u8(OP_GRANT);
        grant.put_u16(2);
        grant.put_u32(7);
        grant.put_bytes(&[4; 32]);
        grant.put_bytes(&[5; 12]);
        grant.put_u16(20);
        grant.put_bytes(&[6; 20]);
        let relayed = keys.handle(1, &grant.into_vec(), &peers(), now);
        assert_eq!(relayed[0].1[9..25], COMMIT);
    }

    fn numbered_request(request_id: u32) -> Vec<u8> {
        let mut data = request(1);
        data[1..5].copy_from_slice(&request_id.to_le_bytes());
        data
    }

    /// Peer 1 owns the content and is at its limit; `waiting` more requests are queued.
    fn full_holder(waiting: usize) -> (ContentKeys, Instant) {
        let (mut keys, now) = (ContentKeys::default(), Instant::now());
        keys.handle(1, &own(), &peers(), now);
        for id in 0..MAX_INFLIGHT_PER_HOLDER + waiting {
            let out = keys.handle(2, &numbered_request(id as u32), &peers(), now);
            assert_eq!(out.len(), usize::from(id < MAX_INFLIGHT_PER_HOLDER));
        }
        (keys, now)
    }

    /// `(holder, request id)` of every request forwarded in `out`.
    fn forwarded(out: &Outbox) -> Vec<(u16, u32)> {
        out.iter()
            .filter(|(_, m)| m[2] == OP_REQUEST)
            .map(|(p, m)| (*p, u32::from_le_bytes(m[5..9].try_into().unwrap())))
            .collect()
    }

    #[test]
    fn grant_hands_the_freed_slot_to_the_oldest_waiting_request() {
        let (mut keys, now) = full_holder(2);
        let mut grant = Writer::new();
        grant.put_u8(OP_GRANT);
        grant.put_u16(2);
        grant.put_u32(0);
        grant.put_bytes(&[4; 32]);
        grant.put_bytes(&[5; 12]);
        grant.put_u16(20);
        grant.put_bytes(&[6; 20]);
        let out = keys.handle(1, &grant.into_vec(), &peers(), now);
        assert_eq!(forwarded(&out), [(1, 8)]);
    }

    #[test]
    fn denial_hands_the_freed_slot_to_the_oldest_waiting_request() {
        let (mut keys, now) = full_holder(2);
        let mut denial = Writer::new();
        denial.put_u8(OP_DENY);
        denial.put_u16(2);
        denial.put_u32(0);
        denial.put_u8(UNAVAILABLE);
        let out = keys.handle(1, &denial.into_vec(), &peers(), now);
        assert_eq!(forwarded(&out), [(1, 8)]);
    }

    #[test]
    fn new_holder_takes_waiting_requests_up_to_its_limit() {
        let (mut keys, now) = full_holder(10);
        let have = [&[OP_HAVE][..], &COMMIT].concat();
        let out = keys.handle(3, &have, &peers(), now);
        let expected: Vec<(u16, u32)> = (8..16).map(|id| (3, id)).collect();
        assert_eq!(forwarded(&out), expected);
        assert!(keys.handle(3, &have, &peers(), now).is_empty());
    }

    #[test]
    fn marker_gets_the_loader_id_and_keeps_the_rest() {
        let mut w = Writer::new();
        w.put_u8(1);
        w.put_string("net");
        w.put_string("\u{1}basis-keyreq-v1:/AB");
        w.put_string("url");
        let stamped = stamp_load_resource(&w.into_vec(), 9);
        let mut r = Reader::new(&stamped);
        r.get_u8().unwrap();
        r.get_string().unwrap();
        assert_eq!(r.get_string().unwrap(), "\u{1}basis-keyreq-v1:9/AB");
        assert_eq!(r.get_string().unwrap(), "url");
    }
}
