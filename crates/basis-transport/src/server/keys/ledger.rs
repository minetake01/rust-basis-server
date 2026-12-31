//! `basis.contentkeys`: who has the keys to which content. A port of C# `BasisContentKeyLedger`
//! and `BasisContentKeyProtocol`. Players hand keys to each other sealed, so the server cannot read
//! them; the keys of what was loaded with a password the server holds and hands out itself.

use basis_clock::Instant;
use basis_wire::wire::{Reader, WireResult, Writer};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

pub const MESSAGE_NAME: &str = "basis.contentkeys";
pub const MESSAGE_ID: u16 = 65;
/// Stands for the server where a player's id is expected.
pub const SERVER: u16 = u16::MAX;
const MARKER: &str = "\u{1}basis-keyreq-v1:";
const TOKEN: &str = "\u{1}basis-keys-v1:";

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
const MAX_QUEUED_PER_CONTENT: usize = 8192;
const MAX_LIVE: usize = 262_144;
const MAX_OWNED_PER_PEER: usize = 1024;
const MAX_TRIES: usize = 4;
const MAX_SESSIONS: usize = 16384;
/// Grants a player got lately, which they may report as bad.
const RECENT: usize = 64;
pub const SALT_BYTES: usize = 16;
pub const KEY_BYTES: usize = 32;
const ENTRY_BYTES: usize = SALT_BYTES + KEY_BYTES;
pub const MAX_ENTRIES: usize = 64;
const TAG_BYTES: usize = basis_crypto::TAG_SIZE;
const MAX_SEALED: usize = 2 + MAX_ENTRIES * ENTRY_BYTES + TAG_BYTES;
const TIMEOUT: Duration = Duration::from_secs(30);
const TICK_INTERVAL: Duration = Duration::from_millis(250);

pub type Id = [u8; 16];
type Public = [u8; 32];
/// Outgoing `(peer id, message)`; the message already starts with [`MESSAGE_ID`].
pub type Outbox = Vec<(u16, Vec<u8>)>;

// ---- what passwords are replaced with

fn hash(label: &str, data: &[u8]) -> Id {
    let digest = Sha256::new().chain_update(label).chain_update(data);
    let mut id = Id::default();
    id.copy_from_slice(&digest.finalize()[..16]);
    id
}

pub fn content_id(url: &str) -> Id {
    hash("basis-content-id-v1\n", format!("{url}\n").as_bytes())
}

/// Names a grant without revealing it.
fn commit_to(grant: &[u8]) -> Id {
    hash("basis-content-commit-v1\n", grant)
}

/// `[count:2]` and that many salts with the key each one leads to.
pub fn is_grant(grant: &[u8]) -> bool {
    let [low, high, entries @ ..] = grant else {
        return false;
    };
    let count = usize::from(u16::from_le_bytes([*low, *high]));
    (1..=MAX_ENTRIES).contains(&count) && entries.len() == count * ENTRY_BYTES
}

/// The text a grant is stored as in place of the password.
pub fn token(grant: &[u8]) -> String {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode(grant);
    format!("{TOKEN}{text}")
}

pub fn grant_from_token(password: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let text = password.strip_prefix(TOKEN)?;
    let grant = base64::engine::general_purpose::STANDARD.decode(text);
    grant.ok().filter(|grant| is_grant(grant))
}

/// Whether a password only says who to ask for the keys.
pub fn is_marker(password: &str) -> bool {
    password.starts_with(MARKER)
}

pub fn server_marker(content: &Id) -> String {
    let hex: String = content.iter().map(|byte| format!("{byte:02X}")).collect();
    format!("{MARKER}{SERVER}/{hex}")
}

/// Who to ask, and for which content if it says so.
pub fn parse_marker(password: &str) -> Option<(u16, Option<Id>)> {
    let rest = password.strip_prefix(MARKER)?;
    let (origin, content) = match rest.split_once('/') {
        Some((origin, hex)) => (origin, Some(parse_id(hex)?)),
        None => (rest, None),
    };
    let digits = origin.bytes().all(|byte| byte.is_ascii_digit());
    Some((origin.parse().ok().filter(|_| digits)?, content))
}

fn parse_id(hex: &str) -> Option<Id> {
    let valid = hex.len() == 32 && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    let value = u128::from_str_radix(hex, 16).ok().filter(|_| valid)?;
    Some(value.to_be_bytes())
}

/// C# `StampFromPeer`: a marker without an origin means whoever sent it.
pub fn stamp(password: &str, peer: u16) -> String {
    match password.strip_prefix(MARKER) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{MARKER}{peer}{rest}"),
        _ => password.to_string(),
    }
}

// ---- the ledger

struct Owner {
    commit: Id,
    departed: bool,
}

struct Ask {
    requester: u16,
    request_id: u32,
    content: Id,
    /// What the content turned out to be, once its owner has said so.
    commit: Id,
    public: Public,
    holder: Option<u16>,
    tried: Vec<u16>,
}

#[derive(Default)]
struct Content {
    /// Held by the server.
    grant: Option<Vec<u8>>,
    holders: Vec<u16>,
    owners: HashSet<u16>,
    waiting: VecDeque<u64>,
    owner_keys: Vec<(u16, Id)>,
    rejected: HashSet<u16>,
}

#[derive(Default)]
struct PeerState {
    inflight: usize,
    pending: usize,
    /// Did not take a request; asked again once it subscribes.
    unreachable: bool,
    holding: HashSet<Id>,
    owns: Vec<(u16, Id)>,
    awaited: HashSet<(u16, Id)>,
    asked: HashSet<u64>,
    serving: HashSet<u64>,
    recent: VecDeque<(Id, u16)>,
}

pub struct ContentKeys {
    /// Players here, and whether they take these messages.
    present: HashMap<u16, bool>,
    peers: HashMap<u16, PeerState>,
    owners: HashMap<(u16, Id), Owner>,
    contents: HashMap<Id, Content>,
    /// Contents with waiting requests.
    queued: HashSet<Id>,
    /// Requests for content its owner has not announced yet.
    awaiting: HashMap<(u16, Id), Vec<u64>>,
    asks: HashMap<u64, Ask>,
    live: HashMap<(u16, u32), u64>,
    timeline: VecDeque<(u64, Instant)>,
    asked: u64,
    fetched: u32,
    private: [u8; 32],
    public: Public,
    /// Keys shared with a player, by whether the server is the holder.
    sessions: HashMap<(bool, Public), [u8; 32]>,
    last_tick: Option<Instant>,
    out: Outbox,
    results: Vec<(u32, Option<Vec<u8>>)>,
}

impl Default for ContentKeys {
    fn default() -> Self {
        let (private, public) = basis_crypto::generate_keypair();
        Self {
            present: HashMap::new(),
            peers: HashMap::new(),
            owners: HashMap::new(),
            contents: HashMap::new(),
            queued: HashSet::new(),
            awaiting: HashMap::new(),
            asks: HashMap::new(),
            live: HashMap::new(),
            timeline: VecDeque::new(),
            asked: 0,
            fetched: 0,
            private,
            public,
            sessions: HashMap::new(),
            last_tick: None,
            out: Outbox::new(),
            results: Vec::new(),
        }
    }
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

/// What a sealed grant is bound to.
fn binding(request_id: u32, commit: &Id, requester: &Public, holder: &Public) -> Vec<u8> {
    [&request_id.to_le_bytes()[..], commit, requester, holder].concat()
}

impl ContentKeys {
    /// Messages to send since the last call.
    pub fn take_out(&mut self) -> Outbox {
        std::mem::take(&mut self.out)
    }

    /// Answers to [`Self::fetch`] since the last call; `None` if nobody had the keys.
    pub fn take_fetched(&mut self) -> Vec<(u32, Option<Vec<u8>>)> {
        std::mem::take(&mut self.results)
    }

    /// Handles one client message (without the leading plugin id). Unreadable ones are dropped.
    pub fn handle(&mut self, peer: u16, data: &[u8]) {
        let _ = self.dispatch(peer, data);
    }

    fn dispatch(&mut self, peer: u16, data: &[u8]) -> WireResult<()> {
        let mut r = Reader::new(data);
        match r.get_u8()? {
            OP_OWN => {
                let (content, commit) = (take(&mut r)?, take(&mut r)?);
                self.own(peer, content, commit);
            }
            OP_HAVE => {
                let commit = take(&mut r)?;
                let content = self.contents.get(&commit);
                if content.is_some_and(|content| !content.rejected.contains(&peer)) {
                    self.add_holder(commit, peer);
                    self.pump(commit);
                }
            }
            OP_DROP => {
                let commit = take(&mut r)?;
                if !self.is_owner(commit, peer) {
                    self.remove_holder(commit, peer);
                }
            }
            OP_REQUEST => {
                let (request_id, origin) = (r.get_u32()?, r.get_u16()?);
                let (content, public) = (take(&mut r)?, take(&mut r)?);
                self.start(peer, request_id, origin, content, public);
            }
            OP_GRANT => {
                let (requester, request_id) = (r.get_u16()?, r.get_u32()?);
                let (public, nonce) = (take(&mut r)?, take(&mut r)?);
                let count = usize::from(r.get_u16()?);
                if count <= TAG_BYTES || count > MAX_SEALED || count > r.remaining() {
                    self.denied(peer, requester, request_id, UNAVAILABLE);
                } else {
                    let sealed = r.get_bytes(count)?;
                    self.granted(peer, requester, request_id, public, nonce, sealed);
                }
            }
            OP_DENY => {
                let (requester, request_id) = (r.get_u16()?, r.get_u32()?);
                self.denied(peer, requester, request_id, r.get_u8()?);
            }
            OP_BAD => {
                let (holder, commit) = (r.get_u16()?, take(&mut r)?);
                let got = |state: &PeerState| state.recent.contains(&(commit, holder));
                if self.peers.get(&peer).is_some_and(got) && !self.is_owner(commit, holder) {
                    self.reject(commit, holder);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn own(&mut self, peer: u16, content: Id, commit: Id) {
        let key = (peer, content);
        if let Some(owner) = self.owners.get_mut(&key) {
            if owner.departed || owner.commit == commit {
                return;
            }
            if let Some(previous) = self.contents.get_mut(&owner.commit) {
                previous.owners.remove(&peer);
            }
            owner.commit = commit;
        } else {
            let state = self.peers.entry(peer).or_default();
            if state.owns.len() >= MAX_OWNED_PER_PEER {
                return;
            }
            state.owns.push(key);
            let departed = false;
            self.owners.insert(key, Owner { commit, departed });
        }
        let owned = self.contents.entry(commit).or_default();
        owned.owner_keys.push(key);
        owned.owners.insert(peer);
        owned.rejected.remove(&peer);
        self.add_holder(commit, peer);
        self.resolve(key, commit);
        self.pump(commit);
    }

    /// Keeps the keys to a content for whoever asks. `grant` must be one.
    pub fn hold(&mut self, content: Id, grant: Vec<u8>) {
        let commit = commit_to(&grant);
        let key = (SERVER, content);
        let departed = false;
        self.owners.insert(key, Owner { commit, departed });
        let held = self.contents.entry(commit).or_default();
        held.grant = Some(grant);
        if !held.owner_keys.contains(&key) {
            held.owner_keys.push(key);
        }
        self.resolve(key, commit);
        self.pump(commit);
    }

    pub fn held(&self, content: &Id) -> Option<&[u8]> {
        let owner = self.owners.get(&(SERVER, *content))?;
        self.contents.get(&owner.commit)?.grant.as_deref()
    }

    /// Asks the players for keys the server is to hold. The number comes back with the answer.
    pub fn fetch(&mut self, origin: u16, content: Id) -> u32 {
        self.fetched = self.fetched.wrapping_add(1);
        self.start(SERVER, self.fetched, origin, content, self.public);
        self.fetched
    }

    pub fn arrive(&mut self, peer: u16) {
        self.present.insert(peer, true);
    }

    /// Whether a player wants these messages has changed.
    pub fn subscribe(&mut self, peer: u16, wanted: bool) {
        self.present.insert(peer, wanted);
        let state = self.peers.get_mut(&peer).filter(|state| state.unreachable);
        if let Some(state) = state {
            state.unreachable = false;
            self.pump_freed(peer);
        }
    }

    pub fn remove_peer(&mut self, peer: u16) {
        self.present.remove(&peer);
        let Some(state) = self.peers.remove(&peer) else {
            return;
        };
        for ask in state.asked {
            self.finish(ask);
        }
        for key in state.owns {
            if let Some(owner) = self.owners.get_mut(&key) {
                owner.departed = true;
            }
        }
        for commit in state.holding {
            if let Some(content) = self.contents.get_mut(&commit) {
                content.owners.remove(&peer);
                self.remove_holder(commit, peer);
            }
        }
        for ask in state.serving {
            self.retry(ask, peer);
        }
        for key in state.awaited {
            for ask in self.awaiting.remove(&key).unwrap_or_default() {
                self.fail(ask, OWNER_LEFT);
            }
        }
    }

    pub fn tick(&mut self, now: Instant) {
        let since = |last: Instant| now.duration_since(last);
        if self
            .last_tick
            .is_some_and(|last| since(last) < TICK_INTERVAL)
        {
            return;
        }
        self.last_tick = Some(now);
        while let Some(&(ask, started)) = self.timeline.front() {
            if self.asks.contains_key(&ask) && since(started) <= TIMEOUT {
                break;
            }
            self.timeline.pop_front();
            self.fail(ask, UNAVAILABLE);
        }
        for commit in self.queued.clone() {
            self.pump(commit);
        }
    }

    // ---- requests

    fn start(&mut self, requester: u16, request_id: u32, origin: u16, content: Id, public: Public) {
        if self.live.contains_key(&(requester, request_id)) {
            return;
        }
        let state = self.peers.entry(requester).or_default();
        let most = match requester {
            SERVER => MAX_LIVE,
            _ => MAX_PENDING_PER_REQUESTER,
        };
        if state.pending >= most || self.live.len() >= MAX_LIVE {
            self.refuse(requester, request_id, BUSY);
            return;
        }
        self.asked += 1;
        let ask = self.asked;
        state.pending += 1;
        state.asked.insert(ask);
        self.live.insert((requester, request_id), ask);
        self.timeline.push_back((ask, Instant::now()));
        let request = Ask {
            requester,
            request_id,
            content,
            commit: Id::default(),
            public,
            holder: None,
            tried: Vec::new(),
        };
        self.asks.insert(ask, request);
        let key = (origin, content);
        let owner = self.owners.get(&key).map(|owner| owner.commit);
        if let Some(commit) = owner.filter(|commit| self.contents.contains_key(commit)) {
            self.route(ask, commit);
            return;
        }
        if origin != SERVER && (origin == requester || !self.present.contains_key(&origin)) {
            self.fail(ask, OWNER_LEFT);
            return;
        }
        self.awaiting.entry(key).or_default().push(ask);
        self.peers.entry(origin).or_default().awaited.insert(key);
    }

    fn granted(
        &mut self,
        holder: u16,
        requester: u16,
        request_id: u32,
        public: Public,
        nonce: [u8; 12],
        sealed: &[u8],
    ) {
        let Some((ask, content, commit)) = self.assigned(holder, requester, request_id) else {
            return;
        };
        if requester == SERVER {
            let bound = binding(request_id, &commit, &self.public, &public);
            let grant = self
                .session(false, public)
                .and_then(|key| basis_crypto::open(&key, &nonce, &bound, sealed))
                .filter(|grant| is_grant(grant) && commit_to(grant) == commit);
            let Some(grant) = grant else {
                if !self.is_owner(commit, holder) {
                    self.reject(commit, holder);
                }
                self.retry(ask, holder);
                self.pump_freed(holder);
                return;
            };
            self.finish(ask);
            self.hold(content, grant.clone());
            self.results.push((request_id, Some(grant)));
        } else {
            self.finish(ask);
            if let Some(state) = self.peers.get_mut(&requester) {
                state.recent.push_back((commit, holder));
                if state.recent.len() > RECENT {
                    state.recent.pop_front();
                }
            }
            self.pass_on(
                requester, holder, request_id, &commit, &public, &nonce, sealed,
            );
        }
        self.pump_freed(holder);
    }

    fn denied(&mut self, holder: u16, requester: u16, request_id: u32, reason: u8) {
        let Some((ask, _, commit)) = self.assigned(holder, requester, request_id) else {
            return;
        };
        if reason == UNKNOWN && !self.is_owner(commit, holder) {
            self.remove_holder(commit, holder);
        }
        self.retry(ask, holder);
        self.pump_freed(holder);
    }

    /// The request `holder` was given, with its content and commit.
    fn assigned(&self, holder: u16, requester: u16, request_id: u32) -> Option<(u64, Id, Id)> {
        let ask = *self.live.get(&(requester, request_id))?;
        let request = &self.asks[&ask];
        (request.holder == Some(holder)).then_some((ask, request.content, request.commit))
    }

    /// An owner has said what a content is.
    fn resolve(&mut self, key: (u16, Id), commit: Id) {
        let Some(asks) = self.awaiting.remove(&key) else {
            return;
        };
        if let Some(origin) = self.peers.get_mut(&key.0) {
            origin.awaited.remove(&key);
        }
        for ask in asks {
            self.route(ask, commit);
        }
    }

    fn route(&mut self, ask: u64, commit: Id) {
        let Some(request) = self.asks.get_mut(&ask) else {
            return;
        };
        request.commit = commit;
        if self.serves_itself(ask) {
            self.serve(ask);
        } else if let Some(holder) = self.pick(ask) {
            self.assign(ask, holder);
        } else if !self.can_ever_serve(ask) {
            let untried = self.asks[&ask].tried.is_empty();
            self.fail(ask, if untried { OWNER_LEFT } else { UNAVAILABLE });
        } else if let Some(content) = self.contents.get_mut(&commit) {
            if content.waiting.len() >= MAX_QUEUED_PER_CONTENT {
                self.fail(ask, BUSY);
            } else {
                content.waiting.push_back(ask);
                self.queued.insert(commit);
            }
        }
    }

    /// Hands out waiting requests for as long as somebody can take them.
    fn pump(&mut self, commit: Id) {
        let first = |keys: &Self| keys.contents.get(&commit)?.waiting.front().copied();
        while let Some(ask) = first(self) {
            let alive = self.asks.contains_key(&ask);
            let own = alive && self.serves_itself(ask);
            let holder = if alive && !own { self.pick(ask) } else { None };
            if alive && !own && holder.is_none() && self.can_ever_serve(ask) {
                return;
            }
            if let Some(content) = self.contents.get_mut(&commit) {
                content.waiting.pop_front();
            }
            match holder {
                Some(holder) => self.assign(ask, holder),
                None if own => self.serve(ask),
                None => self.fail(ask, UNAVAILABLE),
            }
        }
        self.queued.remove(&commit);
    }

    /// `holder` can take another request.
    fn pump_freed(&mut self, holder: u16) {
        let Some(state) = self.peers.get(&holder) else {
            return;
        };
        let held: Vec<Id> = self.queued.intersection(&state.holding).copied().collect();
        for commit in held {
            self.pump(commit);
        }
    }

    /// Whether the server answers a request itself.
    fn serves_itself(&self, ask: u64) -> bool {
        let request = &self.asks[&ask];
        let content = self.contents.get(&request.commit);
        request.requester != SERVER && content.is_some_and(|content| content.grant.is_some())
    }

    /// The less busy of two holders found from a random one on, so none is asked every time.
    fn pick(&self, ask: u64) -> Option<u16> {
        let request = &self.asks[&ask];
        let holders = &self.contents.get(&request.commit)?.holders;
        let start = rand::random::<u32>() as usize % holders.len().max(1);
        let turned = holders[start..].iter().chain(&holders[..start]);
        turned
            .take(64)
            .filter(|holder| request.accepts(**holder))
            .filter_map(|holder| Some((*holder, self.peers.get(holder)?)))
            .filter(|(_, state)| !state.unreachable && state.inflight < MAX_INFLIGHT_PER_HOLDER)
            .take(2)
            .min_by_key(|(_, state)| state.inflight)
            .map(|(holder, _)| holder)
    }

    fn can_ever_serve(&self, ask: u64) -> bool {
        let request = &self.asks[&ask];
        let content = self.contents.get(&request.commit);
        content.is_some_and(|content| {
            content.grant.is_some() && request.requester != SERVER
                || content
                    .holders
                    .iter()
                    .any(|holder| request.accepts(*holder))
        })
    }

    fn assign(&mut self, ask: u64, holder: u16) {
        let Some(request) = self.asks.get_mut(&ask) else {
            return;
        };
        let reachable = self.present.get(&holder) == Some(&true);
        let state = self.peers.entry(holder).or_default();
        if !reachable {
            state.unreachable = true;
            let commit = request.commit;
            self.route(ask, commit);
            return;
        }
        request.holder = Some(holder);
        state.inflight += 1;
        state.serving.insert(ask);
        let mut w = message(OP_REQUEST);
        w.put_u16(request.requester);
        w.put_u32(request.request_id);
        w.put_bytes(&request.commit);
        w.put_bytes(&request.public);
        self.out.push((holder, w.into_vec()));
    }

    fn serve(&mut self, ask: u64) {
        let request = &self.asks[&ask];
        let (requester, request_id) = (request.requester, request.request_id);
        let (commit, public) = (request.commit, request.public);
        let nonce = rand::random();
        let sealed = self.session(true, public).and_then(|key| {
            let bound = binding(request_id, &commit, &public, &self.public);
            let grant = self.contents.get(&commit)?.grant.as_ref()?;
            Some(basis_crypto::seal(&key, &nonce, &bound, grant))
        });
        let Some(sealed) = sealed else {
            self.fail(ask, UNAVAILABLE);
            return;
        };
        self.finish(ask);
        let own = self.public;
        self.pass_on(
            requester, SERVER, request_id, &commit, &own, &nonce, &sealed,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn pass_on(
        &mut self,
        requester: u16,
        holder: u16,
        request_id: u32,
        commit: &Id,
        public: &Public,
        nonce: &[u8; 12],
        sealed: &[u8],
    ) {
        let mut w = message(OP_GRANT);
        w.put_u16(holder);
        w.put_u32(request_id);
        w.put_bytes(commit);
        w.put_bytes(public);
        w.put_bytes(nonce);
        w.put_u16(sealed.len() as u16);
        w.put_bytes(sealed);
        self.out.push((requester, w.into_vec()));
    }

    fn retry(&mut self, ask: u64, failed: u16) {
        self.unassign(ask);
        let Some(request) = self.asks.get_mut(&ask) else {
            return;
        };
        request.tried.push(failed);
        let commit = request.commit;
        if request.tried.len() >= MAX_TRIES || !self.contents.contains_key(&commit) {
            self.fail(ask, UNAVAILABLE);
        } else {
            self.route(ask, commit);
        }
    }

    fn unassign(&mut self, ask: u64) {
        let request = self.asks.get_mut(&ask);
        let holder = request.and_then(|request| request.holder.take());
        if let Some(state) = holder.and_then(|holder| self.peers.get_mut(&holder)) {
            state.inflight -= 1;
            state.serving.remove(&ask);
        }
    }

    fn finish(&mut self, ask: u64) -> Option<Ask> {
        self.unassign(ask);
        let request = self.asks.remove(&ask)?;
        self.live.remove(&(request.requester, request.request_id));
        if let Some(state) = self.peers.get_mut(&request.requester) {
            state.pending -= 1;
            state.asked.remove(&ask);
        }
        Some(request)
    }

    fn fail(&mut self, ask: u64, reason: u8) {
        if let Some(request) = self.finish(ask) {
            self.refuse(request.requester, request.request_id, reason);
        }
    }

    fn refuse(&mut self, requester: u16, request_id: u32, reason: u8) {
        if requester == SERVER {
            self.results.push((request_id, None));
            return;
        }
        let mut w = message(OP_DENY);
        w.put_u32(request_id);
        w.put_u8(reason);
        self.out.push((requester, w.into_vec()));
    }

    // ---- holders

    fn is_owner(&self, commit: Id, peer: u16) -> bool {
        let content = self.contents.get(&commit);
        content.is_some_and(|content| content.owners.contains(&peer))
    }

    fn add_holder(&mut self, commit: Id, peer: u16) {
        let state = self.peers.entry(peer).or_default();
        if state.holding.insert(commit) {
            let content = self.contents.entry(commit).or_default();
            content.holders.push(peer);
        }
    }

    /// This player's copy is wrong; it is not asked again.
    fn reject(&mut self, commit: Id, holder: u16) {
        if let Some(content) = self.contents.get_mut(&commit) {
            content.rejected.insert(holder);
            self.remove_holder(commit, holder);
        }
    }

    fn remove_holder(&mut self, commit: Id, peer: u16) {
        let Some(content) = self.contents.get_mut(&commit) else {
            return;
        };
        content.holders.retain(|holder| *holder != peer);
        if let Some(state) = self.peers.get_mut(&peer) {
            state.holding.remove(&commit);
        }
        if !content.holders.is_empty() || content.grant.is_some() {
            return;
        }
        let Some(content) = self.contents.remove(&commit) else {
            return;
        };
        self.queued.remove(&commit);
        for ask in content.waiting {
            self.fail(ask, OWNER_LEFT);
        }
        for key in content.owner_keys {
            let owner = self.owners.get(&key);
            if owner.is_some_and(|owner| owner.commit == commit && owner.departed) {
                self.owners.remove(&key);
            }
        }
    }

    /// The key shared with a player. The salt names the one who asked first.
    fn session(&mut self, holding: bool, public: Public) -> Option<[u8; 32]> {
        if let Some(key) = self.sessions.get(&(holding, public)) {
            return Some(*key);
        }
        let (requester, holder) = if holding {
            (public, self.public)
        } else {
            (self.public, public)
        };
        let info = b"basis-content-keys-v1";
        let key = basis_crypto::derive_key(&self.private, &public, &requester, &holder, info)?;
        if self.sessions.len() >= MAX_SESSIONS {
            self.sessions.clear();
        }
        self.sessions.insert((holding, public), key);
        Some(key)
    }
}

impl Ask {
    fn accepts(&self, holder: u16) -> bool {
        holder != self.requester && !self.tried.contains(&holder)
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

    fn request(request_id: u32, origin: u16) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(OP_REQUEST);
        w.put_u32(request_id);
        w.put_u16(origin);
        w.put_bytes(&CONTENT);
        w.put_bytes(&[3; 32]);
        w.into_vec()
    }

    fn grant(request_id: u32) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(OP_GRANT);
        w.put_u16(2);
        w.put_u32(request_id);
        w.put_bytes(&[4; 32]);
        w.put_bytes(&[5; 12]);
        w.put_u16(20);
        w.put_bytes(&[6; 20]);
        w.into_vec()
    }

    fn keys() -> ContentKeys {
        let mut keys = ContentKeys::default();
        for peer in 1..=3 {
            keys.arrive(peer);
        }
        keys
    }

    fn say(keys: &mut ContentKeys, peer: u16, message: &[u8]) -> Outbox {
        keys.handle(peer, message);
        keys.take_out()
    }

    #[test]
    fn request_waits_for_owner_then_grant_is_relayed() {
        let mut keys = keys();
        assert!(say(&mut keys, 2, &request(7, 1)).is_empty());
        let forwarded = say(&mut keys, 1, &own());
        assert_eq!(forwarded[0].0, 1);
        assert_eq!(forwarded[0].1[..3], [65, 0, OP_REQUEST]);
        let relayed = say(&mut keys, 1, &grant(7));
        assert_eq!(relayed[0].0, 2);
        assert_eq!(relayed[0].1.len(), 2 + 1 + 2 + 4 + 16 + 32 + 12 + 2 + 20);
    }

    #[test]
    fn departures_and_timeouts_deny_the_requester() {
        let mut keys = keys();
        say(&mut keys, 1, &own());
        say(&mut keys, 2, &request(7, 1));
        keys.remove_peer(1);
        assert_eq!(
            keys.take_out()[0].1[2..],
            [OP_DENY, 7, 0, 0, 0, UNAVAILABLE]
        );
        say(&mut keys, 2, &request(7, 3));
        keys.tick(Instant::now() + TIMEOUT + Duration::from_secs(1));
        assert_eq!(keys.take_out()[0].1.last(), Some(&UNAVAILABLE));
        assert!(keys.asks.is_empty() && keys.live.is_empty() && keys.timeline.is_empty());
    }

    #[test]
    fn grant_keeps_the_commit_the_holder_was_asked_for() {
        let mut keys = keys();
        say(&mut keys, 1, &own());
        say(&mut keys, 2, &request(7, 1));
        let newer = [&[OP_OWN][..], &CONTENT, &[9; 16]].concat();
        say(&mut keys, 1, &newer);
        let relayed = say(&mut keys, 1, &grant(7));
        assert_eq!(relayed[0].1[9..25], COMMIT);
    }

    /// Peer 1 owns the content and is at its limit; `waiting` more requests are queued.
    fn full_holder(waiting: usize) -> ContentKeys {
        let mut keys = keys();
        say(&mut keys, 1, &own());
        for id in 0..MAX_INFLIGHT_PER_HOLDER + waiting {
            let out = say(&mut keys, 2, &request(id as u32, 1));
            assert_eq!(out.len(), usize::from(id < MAX_INFLIGHT_PER_HOLDER));
        }
        keys
    }

    /// `(holder, request id)` of every request forwarded in `out`.
    fn forwarded(out: &Outbox) -> Vec<(u16, u32)> {
        out.iter()
            .filter(|(_, m)| m[2] == OP_REQUEST)
            .map(|(p, m)| (*p, u32::from_le_bytes(m[5..9].try_into().unwrap())))
            .collect()
    }

    #[test]
    fn a_freed_slot_goes_to_the_oldest_waiting_request() {
        let mut denial = Writer::new();
        denial.put_u8(OP_DENY);
        denial.put_u16(2);
        denial.put_u32(0);
        denial.put_u8(UNAVAILABLE);
        for answer in [grant(0), denial.into_vec()] {
            let mut keys = full_holder(2);
            let out = say(&mut keys, 1, &answer);
            assert_eq!(forwarded(&out), [(1, 8)]);
        }
    }

    #[test]
    fn new_holder_takes_waiting_requests_up_to_its_limit() {
        let mut keys = full_holder(10);
        let have = [&[OP_HAVE][..], &COMMIT].concat();
        let out = say(&mut keys, 3, &have);
        let expected: Vec<(u16, u32)> = (8..16).map(|id| (3, id)).collect();
        assert_eq!(forwarded(&out), expected);
        assert!(say(&mut keys, 3, &have).is_empty());
    }

    #[test]
    fn who_does_not_subscribe_is_asked_once_they_do() {
        let mut keys = keys();
        say(&mut keys, 1, &own());
        keys.subscribe(1, false);
        assert!(say(&mut keys, 2, &request(7, 1)).is_empty());
        keys.subscribe(1, true);
        assert_eq!(forwarded(&keys.take_out()), [(1, 7)]);
    }

    fn a_grant() -> Vec<u8> {
        [&[2, 0][..], &[7; 2 * ENTRY_BYTES]].concat()
    }

    #[test]
    fn the_server_hands_out_what_it_holds_so_only_the_requester_can_read_it() {
        let (private, public) = basis_crypto::generate_keypair();
        let mut keys = keys();
        keys.hold(CONTENT, a_grant());
        assert_eq!(keys.held(&CONTENT), Some(&a_grant()[..]));
        let mut asked = request(7, SERVER);
        asked[23..].copy_from_slice(&public);
        let out = say(&mut keys, 2, &asked);
        let (to, sealed) = &out[0];
        assert_eq!((*to, &sealed[2..5]), (2, &[OP_GRANT, 255, 255][..]));
        let commit = commit_to(&a_grant());
        assert_eq!(sealed[9..25], commit);
        let server = keys.public;
        let info = b"basis-content-keys-v1";
        let key = basis_crypto::derive_key(&private, &server, &public, &server, info).unwrap();
        let bound = binding(7, &commit, &public, &server);
        let nonce = sealed[57..69].try_into().unwrap();
        let opened = basis_crypto::open(&key, &nonce, &bound, &sealed[71..]);
        assert_eq!(opened, Some(a_grant()));
    }

    #[test]
    fn the_server_fetches_keys_and_checks_them() {
        let mut keys = keys();
        let commit = commit_to(&a_grant());
        say(&mut keys, 1, &[&[OP_OWN][..], &CONTENT, &commit].concat());
        let ticket = keys.fetch(1, CONTENT);
        let asked = keys.take_out();
        assert_eq!(asked[0].1[3..5], SERVER.to_le_bytes());
        let (private, public) = basis_crypto::generate_keypair();
        let server = keys.public;
        let info = b"basis-content-keys-v1";
        let key = basis_crypto::derive_key(&private, &server, &server, &public, info).unwrap();
        let bound = binding(ticket, &commit, &server, &public);
        let sealed = basis_crypto::seal(&key, &[5; 12], &bound, &a_grant());
        let mut w = Writer::new();
        w.put_u8(OP_GRANT);
        w.put_u16(SERVER);
        w.put_u32(ticket);
        w.put_bytes(&public);
        w.put_bytes(&[5; 12]);
        w.put_u16(sealed.len() as u16);
        w.put_bytes(&sealed);
        keys.handle(1, w.as_slice());
        assert_eq!(keys.take_fetched(), [(ticket, Some(a_grant()))]);
        assert!(keys.held(&CONTENT).is_some());

        let ticket = keys.fetch(1, [8; 16]);
        keys.remove_peer(1);
        assert_eq!(keys.take_fetched(), [(ticket, None)]);
    }

    #[test]
    fn markers_name_who_to_ask() {
        assert_eq!(
            stamp("\u{1}basis-keyreq-v1:/AB", 9),
            "\u{1}basis-keyreq-v1:9/AB"
        );
        assert_eq!(stamp("\u{1}basis-keyreq-v1:7", 9), "\u{1}basis-keyreq-v1:7");
        assert_eq!(stamp("secret", 9), "secret");
        let marker = server_marker(&CONTENT);
        assert_eq!(parse_marker(&marker), Some((SERVER, Some(CONTENT))));
        for bad in ["7/AB", "+7", "x", "70000", ""] {
            assert_eq!(parse_marker(&format!("{MARKER}{bad}")), None, "{bad}");
        }
        assert_eq!(grant_from_token(&token(&a_grant())), Some(a_grant()));
        assert_eq!(grant_from_token(&token(&[1, 0, 3])), None);
    }
}
