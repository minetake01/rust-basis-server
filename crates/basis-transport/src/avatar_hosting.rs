//! `basis.avatarhost`: avatars players have only on their own disk, handed to others through the
//! server. A port of C# `BasisAvatarHostLedger`. Pieces fetched from their owner are kept for the
//! next one who asks.

use basis_clock::Instant;
use basis_wire::Writer;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

pub const MESSAGE_ID: u16 = 64;
pub const MESSAGE_NAME: &str = "basis.avatarhost";

pub const CHUNK_BYTES: usize = 16 * 1024;
const MAX_OFFERS: usize = 4;
const MAX_REQUESTS: usize = 4;
const MAX_FILE_BYTES: i64 = 16 * 1024 * 1024 * 1024;

const OFFER_RESULT: u8 = 10;
const FETCH: u8 = 11;
const CHUNK: u8 = 12;
const FAILED: u8 = 13;

pub const DISABLED: u8 = 1;
const TOO_LARGE: u8 = 2;
const TOO_MANY_OFFERS: u8 = 3;
const UNKNOWN: u8 = 4;
const BAD_RANGE: u8 = 5;
const BUSY: u8 = 6;
const OWNER_FAILED: u8 = 7;
pub const OWNER_LEFT: u8 = 8;

pub type Id = [u8; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Range {
    id: Id,
    start: i64,
    length: i32,
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub enabled: bool,
    pub range_bytes: i64,
    pub cache_bytes: i64,
    pub in_flight_bytes: i64,
    /// Zero or less means no limit.
    pub bytes_per_minute: i64,
}

impl Limits {
    pub fn new(range_megabytes: i32, cache_megabytes: i32) -> Self {
        let bytes = |megabytes: i32| i64::from(megabytes.max(0)) * 1024 * 1024;
        let (range, cache) = (bytes(range_megabytes), bytes(cache_megabytes));
        Self {
            enabled: range > 0,
            range_bytes: range,
            cache_bytes: cache,
            in_flight_bytes: cache.max(range * 2),
            bytes_per_minute: range * 2,
        }
    }
}

struct Offer {
    length: i64,
    owners: Vec<u16>,
}

struct Fetch {
    range: Range,
    owner: u16,
    data: Vec<u8>,
    /// Players and the numbers of their requests.
    waiters: Vec<(u16, u32)>,
}

struct Piece {
    data: Arc<Vec<u8>>,
    /// Where the piece is in `data`, and in what was asked for.
    from: usize,
    offset: usize,
    length: usize,
}

#[derive(Default)]
pub struct Hosting {
    offers: HashMap<Id, Offer>,
    owned: HashMap<u16, Vec<Id>>,
    cache: HashMap<Range, Arc<Vec<u8>>>,
    /// Cached ranges, the one unused for longest first.
    order: VecDeque<Range>,
    cached: i64,
    fetches: HashMap<u32, Fetch>,
    in_flight: i64,
    last_fetch: u32,
    budgets: HashMap<u16, (f64, Instant)>,
    /// Pieces on their way to a player, by the number of their request.
    streams: HashMap<(u16, u32), VecDeque<Piece>>,
    out: Vec<(u16, Vec<u8>)>,
}

pub fn message(op: u8) -> Writer {
    let mut w = Writer::new();
    w.put_u16(MESSAGE_ID);
    w.put_u8(op);
    w
}

impl Hosting {
    pub fn take_out(&mut self) -> Vec<(u16, Vec<u8>)> {
        std::mem::take(&mut self.out)
    }

    pub fn is_offered_by(&self, owner: u16, id: &Id) -> bool {
        let offer = self.offers.get(id);
        offer.is_some_and(|offer| offer.owners.contains(&owner))
    }

    pub fn owners(&self) -> Vec<u16> {
        self.owned.keys().copied().collect()
    }

    pub fn offer(&mut self, owner: u16, id: Id, length: i64, limits: &Limits) {
        let reason = self.take_offer(owner, id, length, limits).err();
        let mut w = message(OFFER_RESULT);
        w.put_bytes(&id);
        w.put_bool(reason.is_none());
        w.put_u8(reason.unwrap_or(0));
        self.out.push((owner, w.into_vec()));
    }

    fn take_offer(&mut self, owner: u16, id: Id, length: i64, limits: &Limits) -> Result<(), u8> {
        if !limits.enabled {
            return Err(DISABLED);
        }
        if !(1..=MAX_FILE_BYTES).contains(&length) {
            return Err(TOO_LARGE);
        }
        let known = self.offers.get(&id).map(|offer| offer.length);
        let same = known.is_none_or(|known| known == length);
        let owned = self.owned.entry(owner).or_default();
        if owned.contains(&id) {
            return if same { Ok(()) } else { Err(BAD_RANGE) };
        }
        if owned.len() >= MAX_OFFERS {
            return Err(TOO_MANY_OFFERS);
        }
        if !same {
            return Err(BAD_RANGE);
        }
        owned.push(id);
        let owners = Vec::new();
        let offer = self.offers.entry(id).or_insert(Offer { length, owners });
        offer.owners.push(owner);
        Ok(())
    }

    /// An owner `reachable` directly who can serve this range, unless the server has it already.
    pub fn direct_owner(
        &self,
        requester: u16,
        (id, start, length): (Id, i64, i32),
        reachable: impl Fn(u16) -> bool,
    ) -> Option<u16> {
        let offer = self.offers.get(&id)?;
        let range = Range { id, start, length };
        if !offer.contains(&range) || self.cache.contains_key(&range) {
            return None;
        }
        let mut owners = offer.owners.iter().copied();
        owners.find(|owner| *owner != requester && reachable(*owner))
    }

    pub fn request(
        &mut self,
        requester: u16,
        request_id: u32,
        (id, start, length): (Id, i64, i32),
        limits: &Limits,
    ) {
        let range = Range { id, start, length };
        if let Err(reason) = self.start(requester, request_id, range, limits) {
            self.fail(requester, request_id, reason);
        }
    }

    fn start(
        &mut self,
        requester: u16,
        request_id: u32,
        range: Range,
        limits: &Limits,
    ) -> Result<(), u8> {
        let offer = self.offers.get(&range.id).ok_or(UNKNOWN)?;
        if !offer.contains(&range) {
            return Err(BAD_RANGE);
        }
        if i64::from(range.length) > limits.range_bytes {
            return Err(TOO_LARGE);
        }
        let owner = offer.owners.first().copied();
        if !self.spend(requester, range.length, limits.bytes_per_minute) {
            return Err(BUSY);
        }
        if let Some(data) = self.cache.get(&range).cloned() {
            self.order.retain(|other| *other != range);
            self.order.push_back(range);
            self.stream((requester, request_id), 0, data);
            return Ok(());
        }
        let waiters = self.fetches.values().flat_map(|fetch| &fetch.waiters);
        if waiters.filter(|(player, _)| *player == requester).count() >= MAX_REQUESTS {
            return Err(BUSY);
        }
        let running = self.fetches.values_mut().find(|fetch| fetch.range == range);
        if let Some(fetch) = running {
            fetch.waiters.push((requester, request_id));
            if !fetch.data.is_empty() {
                let so_far = Arc::new(fetch.data.clone());
                self.stream((requester, request_id), 0, so_far);
            }
            return Ok(());
        }
        if self.in_flight + i64::from(range.length) > limits.in_flight_bytes {
            return Err(BUSY);
        }
        let owner = owner.ok_or(BUSY)?;
        if owner == requester {
            return Err(BAD_RANGE);
        }
        self.last_fetch = self.last_fetch.wrapping_add(1);
        self.in_flight += i64::from(range.length);
        let fetch = Fetch {
            range,
            owner,
            data: Vec::new(),
            waiters: vec![(requester, request_id)],
        };
        self.fetches.insert(self.last_fetch, fetch);
        let mut w = message(FETCH);
        w.put_u32(self.last_fetch);
        w.put_bytes(&range.id);
        w.put_i64(range.start);
        w.put_i32(range.length);
        self.out.push((owner, w.into_vec()));
        Ok(())
    }

    /// A piece from an owner. Pieces must come in order.
    pub fn owner_chunk(
        &mut self,
        owner: u16,
        fetch_id: u32,
        offset: i32,
        data: &[u8],
        cache_bytes: i64,
    ) {
        let fetch = self.fetches.get_mut(&fetch_id);
        let Some(fetch) = fetch.filter(|fetch| fetch.owner == owner) else {
            return;
        };
        let received = fetch.data.len();
        let length = fetch.range.length as usize;
        if usize::try_from(offset) != Ok(received) || data.len() > length - received {
            self.fail_fetch(fetch_id, OWNER_FAILED);
            return;
        }
        fetch.data.extend_from_slice(data);
        let complete = fetch.data.len() == length;
        let piece = Arc::new(data.to_vec());
        for waiter in fetch.waiters.clone() {
            self.stream(waiter, received, Arc::clone(&piece));
        }
        if complete {
            if let Some(fetch) = self.end_fetch(fetch_id) {
                self.store(fetch.range, fetch.data, cache_bytes);
            }
        }
    }

    pub fn owner_failed(&mut self, owner: u16, fetch_id: u32) {
        let fetch = self.fetches.get(&fetch_id);
        if fetch.is_some_and(|fetch| fetch.owner == owner) {
            self.fail_fetch(fetch_id, OWNER_FAILED);
        }
    }

    pub fn withdraw(&mut self, owner: u16, id: &Id, reason: u8) {
        if let Some(owned) = self.owned.get_mut(&owner) {
            owned.retain(|other| other != id);
        }
        let Some(offer) = self.offers.get_mut(id) else {
            return;
        };
        if !offer.owners.contains(&owner) {
            return;
        }
        offer.owners.retain(|other| *other != owner);
        let orphaned = offer.owners.is_empty();
        let fetches = self.fetches.iter();
        let lost: Vec<u32> = fetches
            .filter(|(_, fetch)| fetch.owner == owner && fetch.range.id == *id)
            .map(|(number, _)| *number)
            .collect();
        for fetch in lost {
            self.fail_fetch(fetch, reason);
        }
        if orphaned {
            self.offers.remove(id);
            let cached = self.cache.keys().filter(|range| range.id == *id);
            for range in cached.copied().collect::<Vec<_>>() {
                self.drop_cached(&range);
            }
        }
    }

    pub fn withdraw_all(&mut self, owner: u16, reason: u8) {
        for id in self.owned.remove(&owner).unwrap_or_default() {
            self.withdraw(owner, &id, reason);
        }
    }

    pub fn remove_peer(&mut self, peer: u16) {
        self.withdraw_all(peer, OWNER_LEFT);
        for fetch in self.fetches.values_mut() {
            fetch.waiters.retain(|(player, _)| *player != peer);
        }
        self.budgets.remove(&peer);
        self.streams.retain(|(player, _), _| *player != peer);
    }

    /// Forgets what was used longest ago until only this much is left.
    pub fn trim(&mut self, cache_bytes: i64) {
        while self.cached > cache_bytes.max(0) {
            let Some(oldest) = self.order.front().copied() else {
                return;
            };
            self.drop_cached(&oldest);
        }
    }

    /// The next piece for every stream whose player has `room`.
    pub fn pump(&mut self, room: impl Fn(u16) -> bool) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        self.streams.retain(|(player, request_id), pieces| {
            if room(*player) {
                if let Some(piece) = pieces.pop_front() {
                    let mut w = message(CHUNK);
                    w.put_u32(*request_id);
                    w.put_i32(piece.offset as i32);
                    w.put_i32(piece.length as i32);
                    w.put_bytes(&piece.data[piece.from..piece.from + piece.length]);
                    out.push((*player, w.into_vec()));
                }
            }
            !pieces.is_empty()
        });
        out
    }

    fn stream(&mut self, to: (u16, u32), offset: usize, data: Arc<Vec<u8>>) {
        let pieces = self.streams.entry(to).or_default();
        for from in (0..data.len()).step_by(CHUNK_BYTES) {
            pieces.push_back(Piece {
                from,
                offset: offset + from,
                length: CHUNK_BYTES.min(data.len() - from),
                data: Arc::clone(&data),
            });
        }
    }

    fn fail(&mut self, player: u16, request_id: u32, reason: u8) {
        self.streams.remove(&(player, request_id));
        let mut w = message(FAILED);
        w.put_u32(request_id);
        w.put_u8(reason);
        self.out.push((player, w.into_vec()));
    }

    fn fail_fetch(&mut self, fetch_id: u32, reason: u8) {
        if let Some(fetch) = self.end_fetch(fetch_id) {
            for (player, request_id) in fetch.waiters {
                self.fail(player, request_id, reason);
            }
        }
    }

    fn end_fetch(&mut self, fetch_id: u32) -> Option<Fetch> {
        let fetch = self.fetches.remove(&fetch_id)?;
        self.in_flight -= i64::from(fetch.range.length);
        Some(fetch)
    }

    fn spend(&mut self, player: u16, bytes: i32, per_minute: i64) -> bool {
        if per_minute <= 0 {
            return true;
        }
        let (now, most) = (Instant::now(), per_minute as f64);
        let (tokens, last) = self.budgets.get(&player).copied().unwrap_or((most, now));
        let gained = now.duration_since(last).as_secs_f64() * most / 60.0;
        let tokens = (tokens + gained).min(most);
        let enough = tokens >= f64::from(bytes);
        let left = if enough {
            tokens - f64::from(bytes)
        } else {
            tokens
        };
        self.budgets.insert(player, (left, now));
        enough
    }

    fn store(&mut self, range: Range, data: Vec<u8>, cache_bytes: i64) {
        let bytes = data.len() as i64;
        let wanted = self.offers.contains_key(&range.id) && !self.cache.contains_key(&range);
        if bytes <= cache_bytes && wanted {
            self.trim(cache_bytes - bytes);
            self.cache.insert(range, Arc::new(data));
            self.order.push_back(range);
            self.cached += bytes;
        }
    }

    fn drop_cached(&mut self, range: &Range) {
        if let Some(data) = self.cache.remove(range) {
            self.order.retain(|other| other != range);
            self.cached -= data.len() as i64;
        }
    }
}

impl Offer {
    fn contains(&self, range: &Range) -> bool {
        let length = i64::from(range.length);
        range.start >= 0 && length > 0 && range.start <= self.length - length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Id = [7; 16];

    fn limits() -> Limits {
        Limits::new(1, 1)
    }

    fn offered(length: i64) -> Hosting {
        let mut hosting = Hosting::default();
        hosting.offer(1, ID, length, &limits());
        let accepted = [&[64, 0, OFFER_RESULT][..], &ID, &[1, 0]].concat();
        assert_eq!(hosting.take_out(), [(1, accepted)]);
        hosting
    }

    /// Offsets and lengths of the pieces a player gets.
    fn pieces(hosting: &mut Hosting, player: u16) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        loop {
            let sent = hosting.pump(|to| to == player);
            if sent.is_empty() {
                return out;
            }
            for (_, message) in sent {
                let number =
                    |at: usize| i32::from_le_bytes(message[at..at + 4].try_into().unwrap());
                assert_eq!(message.len(), 15 + number(11) as usize);
                out.push((number(7), number(11)));
            }
        }
    }

    fn reasons(hosting: &mut Hosting) -> Vec<(u16, u8)> {
        let failed = hosting
            .take_out()
            .into_iter()
            .filter(|(_, m)| m[2] == FAILED);
        failed.map(|(to, m)| (to, m[7])).collect()
    }

    #[test]
    fn one_fetch_serves_everybody_who_asks_and_the_next_come_from_memory() {
        let mut hosting = offered(100_000);
        hosting.request(2, 5, (ID, 0, 40_000), &limits());
        let asked = hosting.take_out();
        assert_eq!((asked.len(), asked[0].0, asked[0].1[2]), (1, 1, FETCH));
        hosting.owner_chunk(1, 1, 0, &[1; CHUNK_BYTES], 1 << 20);
        hosting.request(3, 9, (ID, 0, 40_000), &limits());
        assert!(hosting.take_out().is_empty(), "already being fetched");
        hosting.owner_chunk(1, 1, CHUNK_BYTES as i32, &[1; CHUNK_BYTES], 1 << 20);
        hosting.owner_chunk(1, 1, 32768, &[1; 40_000 - 32768], 1 << 20);
        let whole = [(0, 16384), (16384, 16384), (32768, 7232)];
        assert_eq!(pieces(&mut hosting, 2), whole);
        assert_eq!(pieces(&mut hosting, 3), whole);
        hosting.request(4, 1, (ID, 0, 40_000), &limits());
        assert!(hosting.take_out().is_empty());
        assert_eq!(pieces(&mut hosting, 4), whole);
        assert_eq!((hosting.in_flight, hosting.cached), (0, 40_000));
        hosting.trim(39_999);
        assert!(hosting.cache.is_empty() && hosting.order.is_empty());
    }

    #[test]
    fn requests_nobody_can_serve_fail_with_a_reason() {
        let mut hosting = offered(4 << 20);
        for (range, reason) in [
            (([0; 16], 0, 1), UNKNOWN),
            ((ID, -1, 1), BAD_RANGE),
            ((ID, 4 << 20, 1), BAD_RANGE),
            ((ID, 0, 0), BAD_RANGE),
            ((ID, 0, (1 << 20) + 1), TOO_LARGE),
        ] {
            hosting.request(2, 1, range, &limits());
            assert_eq!(reasons(&mut hosting), [(2, reason)], "{range:?}");
        }
        hosting.request(1, 1, (ID, 0, 1), &limits());
        assert_eq!(reasons(&mut hosting), [(1, BAD_RANGE)], "its own file");
        for start in 0..5 {
            hosting.request(2, start, (ID, i64::from(start), 1), &limits());
        }
        assert_eq!(reasons(&mut hosting), [(2, BUSY)], "four at a time");
        hosting.request(3, 1, (ID, 0, 1 << 20), &limits());
        hosting.request(3, 2, (ID, 9, 1 << 20), &limits());
        assert_eq!(reasons(&mut hosting), [(3, BUSY)], "too much at once");
    }

    #[test]
    fn a_misbehaving_or_leaving_owner_ends_the_fetch() {
        for leave in [false, true] {
            let mut hosting = offered(1000);
            hosting.request(2, 5, (ID, 0, 1000), &limits());
            hosting.owner_chunk(3, 1, 0, &[0; 10], 0);
            hosting.owner_chunk(1, 1, 0, &[0; 10], 0);
            hosting.take_out();
            let reason = if leave {
                hosting.remove_peer(1);
                OWNER_LEFT
            } else {
                hosting.owner_chunk(1, 1, 11, &[0; 10], 0);
                OWNER_FAILED
            };
            assert_eq!(reasons(&mut hosting), [(2, reason)]);
            assert!(pieces(&mut hosting, 2).is_empty(), "the rest is dropped");
            assert_eq!(hosting.in_flight, 0);
            assert_eq!(hosting.offers.is_empty(), leave);
        }
    }

    #[test]
    fn offers_are_limited_and_must_agree_on_the_length() {
        let mut hosting = offered(1000);
        let mut offer = |owner, id: u8, length| {
            hosting.offer(owner, [id; 16], length, &limits());
            hosting.take_out()[0].1[20]
        };
        assert_eq!(offer(1, 7, 1000), 0, "again");
        assert_eq!(offer(1, 7, 999), BAD_RANGE);
        assert_eq!(offer(2, 7, 999), BAD_RANGE);
        assert_eq!(offer(2, 7, 1000), 0);
        assert_eq!(offer(2, 1, 0), TOO_LARGE);
        for id in 1..=3 {
            assert_eq!(offer(2, id, 1), 0);
        }
        assert_eq!(offer(2, 4, 1), TOO_MANY_OFFERS);
        hosting.offer(3, ID, 1000, &Limits::new(0, 0));
        assert_eq!(hosting.take_out()[0].1[20], DISABLED);
        hosting.withdraw(1, &ID, OWNER_LEFT);
        assert!(hosting.is_offered_by(2, &ID) && !hosting.is_offered_by(1, &ID));
        let direct = |reachable| hosting.direct_owner(9, (ID, 0, 5), |_| reachable);
        assert_eq!((direct(true), direct(false)), (Some(2), None));
    }
}
