//! What worlds and props store for each player: a port of C# `BasisStorageService`,
//! `BasisStorageRecord` and the file and memory backends. Files are the same, so a server can
//! take over the `storage` folder of the official one.

use basis_clock::{Busy, Disk, Instant};
use basis_logging::{error, info, warn};
use basis_protocol::dotnet::is_format;
use basis_wire::{Reader, Writer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_NAME: usize = 64;
const MAX_VALUE: usize = u16::MAX as usize;
const MAX_ENTRIES: usize = 1024;
const MAX_SCOPES: usize = 64;
const MAX_OWNER: usize = 256;
const MAX_BYTES_PER_PLAYER: usize = 1024 * 1024;
const HASH_BYTES: usize = 32;
/// What a file costs beyond its content.
const RECORD_OVERHEAD: i64 = 4096;
const LANES: usize = 4;
const LANE_QUEUE: usize = 1024;
const LANE_CACHE: usize = 16 * 1024 * 1024;
/// How exactly the last use of a record is known.
const TOUCH_INTERVAL: Duration = Duration::from_secs(3600);
const FIRST_EXPIRY: Duration = Duration::from_secs(300);
const EXPIRY_INTERVAL: Duration = Duration::from_secs(3600);
const MAX_BUDGETS: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Get,
    Set,
    Delete,
    Keys,
    Usage,
    Clear,
}

impl Op {
    fn read(byte: u8) -> Option<Self> {
        use Op::{Clear, Delete, Get, Keys, Set, Usage};
        [Get, Set, Delete, Keys, Usage, Clear]
            .get(usize::from(byte))
            .copied()
    }

    fn mutates(self) -> bool {
        matches!(self, Self::Set | Self::Delete | Self::Clear)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok = 0,
    NotFound = 1,
    Denied = 2,
    Full = 3,
    RateLimited = 4,
    Invalid = 5,
    Unavailable = 6,
    Busy = 7,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub op: Op,
    pub id: u16,
    /// `None` if the rest could not be read.
    pub body: Option<Body>,
}

#[derive(Debug, Clone)]
pub struct Body {
    scope: String,
    key: String,
    value: Vec<u8>,
}

fn is_name(text: &str) -> bool {
    let bad = |c: char| c.is_control() || is_format(c) || matches!(c, '\u{2028}' | '\u{2029}');
    (1..=MAX_NAME).contains(&text.len()) && text.trim() == text && !text.contains(bad)
}

impl Request {
    /// `None` if it is not even clear what to answer to.
    pub fn read(payload: &[u8]) -> Option<Self> {
        let mut r = Reader::new(payload);
        let op = Op::read(r.get_u8().ok()?)?;
        let id = r.get_u16().ok()?;
        let body = Self::read_body(op, &mut r);
        Some(Self { op, id, body })
    }

    fn read_body(op: Op, r: &mut Reader<'_>) -> Option<Body> {
        let mut blob = |most: usize| {
            let length = usize::from(r.get_u16().ok()?);
            let blob = r.get_bytes(length).ok()?;
            (length <= most).then(|| blob.to_vec())
        };
        let name = |blob: Vec<u8>| String::from_utf8(blob).ok().filter(|name| is_name(name));
        let mut body = Body {
            scope: name(blob(MAX_NAME)?)?,
            key: String::new(),
            value: Vec::new(),
        };
        if matches!(op, Op::Get | Op::Set | Op::Delete) {
            body.key = name(blob(MAX_NAME)?)?;
        }
        if op == Op::Set {
            body.value = blob(MAX_VALUE)?;
        }
        r.is_empty().then_some(body)
    }
}

#[derive(Debug, Default)]
struct Answer {
    used: usize,
    value: Vec<u8>,
    keys: Vec<String>,
}

fn build_reply(op: Op, id: u16, status: Status, limit: usize, answer: &Answer) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(op as u8);
    w.put_u16(id);
    w.put_u8(status as u8);
    w.put_i32(answer.used as i32);
    w.put_i32(limit as i32);
    let mut blob = |data: &[u8]| {
        w.put_u16(data.len() as u16);
        w.put_bytes(data);
    };
    match (status, op) {
        (Status::Ok, Op::Get) => blob(&answer.value),
        (Status::Ok, Op::Keys) => {
            let count = (answer.keys.len() as u16).to_le_bytes();
            let keys = answer.keys.iter().flat_map(|key| {
                let length = (key.len() as u16).to_le_bytes();
                [&length[..], key.as_bytes()].concat()
            });
            let list: Vec<u8> = count.into_iter().chain(keys).collect();
            w.put_bytes(&list);
        }
        _ => {}
    }
    w.into_vec()
}

// ---- records

/// Everything stored for one player. Order is that of the bytes; .NET orders by UTF-16 units,
/// which only differs for rare characters.
#[derive(Debug, Clone, Default, PartialEq)]
struct Record {
    owner: String,
    revision: i64,
    used: usize,
    scopes: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
}

fn owner_key(owner: &str) -> String {
    let digest = Sha256::digest(owner);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_owner_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Record {
    fn new(owner: &str) -> Self {
        Self {
            owner: owner.into(),
            ..Self::default()
        }
    }

    fn get(&self, body: &Body) -> Option<&Vec<u8>> {
        self.scopes.get(&body.scope)?.get(&body.key)
    }

    fn measure(&mut self) {
        let entry = |(key, value): (&String, &Vec<u8>)| 3 + key.len() + value.len();
        let scopes = self.scopes.iter();
        self.used = scopes
            .map(|(name, entries)| 3 + name.len() + entries.iter().map(entry).sum::<usize>())
            .sum();
    }

    /// Whether anything changed, or why not.
    fn change(&mut self, op: Op, body: &Body, limit: usize) -> Result<bool, Status> {
        match op {
            Op::Set => {
                let entries: usize = self.scopes.values().map(BTreeMap::len).sum();
                let is_new = self.get(body).is_none();
                let new_scope = !self.scopes.contains_key(&body.scope);
                if is_new
                    && (new_scope && self.scopes.len() >= MAX_SCOPES || entries >= MAX_ENTRIES)
                {
                    return Err(Status::Full);
                }
                let scope = self.scopes.entry(body.scope.clone()).or_default();
                scope.insert(body.key.clone(), body.value.clone());
                let before = self.used;
                self.measure();
                if self.used > before && self.used > limit.min(MAX_BYTES_PER_PLAYER) {
                    return Err(Status::Full);
                }
                Ok(true)
            }
            Op::Delete => {
                let scope = self.scopes.get_mut(&body.scope).ok_or(Status::NotFound)?;
                scope.remove(&body.key).ok_or(Status::NotFound)?;
                if scope.is_empty() {
                    self.scopes.remove(&body.scope);
                }
                self.measure();
                Ok(true)
            }
            _ => {
                let cleared = self.scopes.remove(&body.scope).is_some();
                self.measure();
                Ok(cleared)
            }
        }
    }

    fn build(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_bytes(b"BSTR\x01\0\0\0");
        w.put_i64(self.revision);
        w.put_u16(self.owner.len() as u16);
        w.put_bytes(self.owner.as_bytes());
        w.put_u16(self.scopes.len() as u16);
        for (name, entries) in &self.scopes {
            w.put_u8(name.len() as u8);
            w.put_bytes(name.as_bytes());
            w.put_u16(entries.len() as u16);
            for (key, value) in entries {
                w.put_u8(key.len() as u8);
                w.put_bytes(key.as_bytes());
                w.put_u16(value.len() as u16);
                w.put_bytes(value);
            }
        }
        let digest = Sha256::digest(w.as_slice());
        w.put_bytes(&digest);
        w.into_vec()
    }

    /// `None` unless it is intact and belongs to `owner`.
    fn parse(data: &[u8], owner: &str) -> Option<Self> {
        let (content, digest) = data.split_at_checked(data.len().checked_sub(HASH_BYTES)?)?;
        if Sha256::digest(content)[..] != *digest {
            return None;
        }
        let mut r = Reader::new(content);
        if r.get_bytes(8).ok()? != b"BSTR\x01\0\0\0" {
            return None;
        }
        let mut record = Self::new(owner);
        record.revision = r.get_i64().ok().filter(|revision| *revision >= 0)?;
        let length = usize::from(r.get_u16().ok()?);
        if r.get_bytes(length).ok()? != owner.as_bytes() {
            return None;
        }
        let name = |r: &mut Reader<'_>| {
            let length = usize::from(r.get_u8().ok()?);
            let name = r.get_bytes(length).ok()?.to_vec();
            String::from_utf8(name).ok().filter(|name| is_name(name))
        };
        let mut count = 0;
        for _ in 0..r.get_u16().ok()? {
            let (scope, mut entries) = (name(&mut r)?, BTreeMap::new());
            let expected = usize::from(r.get_u16().ok()?);
            for _ in 0..expected {
                let key = name(&mut r)?;
                let length = usize::from(r.get_u16().ok()?);
                entries.insert(key, r.get_bytes(length).ok()?.to_vec());
            }
            count += expected;
            if expected == 0 || entries.len() != expected {
                return None;
            }
            if record.scopes.insert(scope, entries).is_some() {
                return None;
            }
        }
        record.measure();
        let sized = record.used <= MAX_BYTES_PER_PLAYER && count <= MAX_ENTRIES;
        (r.is_empty() && sized && record.scopes.len() <= MAX_SCOPES).then_some(record)
    }
}

// ---- where records are kept

enum Backend {
    Memory(Mutex<HashMap<String, (Vec<u8>, i64)>>),
    /// The folder of the players, and the lock that keeps a second server away.
    Files(PathBuf, #[allow(dead_code)] File),
}

fn unix_milliseconds(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_millis() as i64
}

fn now_milliseconds() -> i64 {
    unix_milliseconds(SystemTime::now())
}

/// A missing file is not an error here.
fn if_there<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn poisoned<T>(_: T) -> io::Error {
    io::Error::other("a storage thread failed")
}

impl Backend {
    fn open_files(root: &Path) -> io::Result<Self> {
        let players = root.join("players");
        fs::create_dir_all(&players)?;
        let mut options = File::options();
        options.create(true).truncate(false).read(true).write(true);
        let lock = options.open(root.join(".lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let backend = Self::Files(players, lock);
        // Left over from a crash.
        for file in backend.files("tmp")? {
            fs::remove_file(file)?;
        }
        Ok(backend)
    }

    fn files(&self, kind: &str) -> io::Result<Vec<PathBuf>> {
        let Self::Files(players, _) = self else {
            return Ok(Vec::new());
        };
        let mut files = Vec::new();
        for folder in fs::read_dir(players)? {
            let folder = folder?.path();
            if folder.is_dir() {
                for file in fs::read_dir(folder)? {
                    files.push(file?.path());
                }
            }
        }
        files.retain(|file| file.extension().is_some_and(|other| other == kind));
        Ok(files)
    }

    fn path(players: &Path, key: &str) -> PathBuf {
        players.join(&key[..2]).join(format!("{key}.bsr"))
    }

    /// Every record: key, size and when it was last used.
    fn list(&self) -> io::Result<Vec<(String, i64, i64)>> {
        if let Self::Memory(records) = self {
            let records = records.lock().map_err(poisoned)?;
            let info = |(key, (data, used)): (&String, &(Vec<u8>, i64))| {
                (key.clone(), data.len() as i64, *used)
            };
            return Ok(records.iter().map(info).collect());
        }
        let mut out = Vec::new();
        for file in self.files("bsr")? {
            let key = file.file_stem().and_then(|name| name.to_str());
            let Some(key) = key.filter(|key| is_owner_key(key)) else {
                continue;
            };
            if let Some(about) = if_there(fs::metadata(&file))? {
                let used = unix_milliseconds(about.modified()?);
                out.push((key.to_string(), about.len() as i64, used));
            }
        }
        Ok(out)
    }

    fn load(&self, key: &str) -> io::Result<Option<(Vec<u8>, i64)>> {
        match self {
            Self::Memory(records) => Ok(records.lock().map_err(poisoned)?.get(key).cloned()),
            Self::Files(players, _) => {
                let path = Self::path(players, key);
                let Some(data) = if_there(fs::read(&path))? else {
                    return Ok(None);
                };
                let used = unix_milliseconds(fs::metadata(&path)?.modified()?);
                Ok(Some((data, used)))
            }
        }
    }

    fn save(&self, key: &str, data: Vec<u8>) -> io::Result<()> {
        match self {
            Self::Memory(records) => {
                let mut records = records.lock().map_err(poisoned)?;
                records.insert(key.into(), (data, now_milliseconds()));
                Ok(())
            }
            Self::Files(players, _) => {
                let path = Self::path(players, key);
                let temporary = path.with_extension("bsr.tmp");
                fs::create_dir_all(players.join(&key[..2]))?;
                let mut file = File::create(&temporary)?;
                file.write_all(&data)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&temporary, &path)
            }
        }
    }

    fn delete(&self, key: &str) -> io::Result<()> {
        match self {
            Self::Memory(records) => {
                records.lock().map_err(poisoned)?.remove(key);
                Ok(())
            }
            Self::Files(players, _) => {
                if_there(fs::remove_file(Self::path(players, key))).map(|_| ())
            }
        }
    }

    /// Notes that a record was used, for the removal of forgotten ones.
    fn touch(&self, key: &str) -> io::Result<()> {
        match self {
            Self::Memory(records) => {
                if let Some(record) = records.lock().map_err(poisoned)?.get_mut(key) {
                    record.1 = now_milliseconds();
                }
                Ok(())
            }
            Self::Files(players, _) => {
                let mut options = File::options();
                let file = options.write(true).open(Self::path(players, key))?;
                file.set_modified(SystemTime::now())
            }
        }
    }

    /// Puts a damaged record aside.
    fn quarantine(&self, key: &str) -> io::Result<()> {
        let Self::Files(players, _) = self else {
            return self.delete(key);
        };
        let path = Self::path(players, key);
        let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S%3f");
        let aside = path.with_extension(format!("bsr.corrupt-{stamp}"));
        fs::rename(path, aside)
    }
}

// ---- limits

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub bytes_per_player: usize,
    pub total_bytes: i64,
    /// How many players may start saving: per address in a window, and per hour in total.
    pub new_per_address: u32,
    pub new_window: Duration,
    pub new_per_hour: u32,
}

/// Slows down machines that fill the server with made-up identities.
#[derive(Default)]
struct Newcomers {
    /// Tokens left, and when that was counted. The key `None` is the whole server.
    buckets: HashMap<Option<String>, (f64, Instant)>,
}

impl Newcomers {
    fn admit(&mut self, network: &str, limits: &Limits, now: Instant) -> bool {
        let hour = Duration::from_secs(3600);
        let refilled = |bucket: Option<&(f64, Instant)>, most: u32, period: Duration| {
            let most = f64::from(most);
            bucket.map_or(most, |(tokens, at)| {
                let gained = now.duration_since(*at).as_secs_f64() * most / period.as_secs_f64();
                (tokens + gained).min(most)
            })
        };
        let (per_address, window) = (limits.new_per_address, limits.new_window);
        self.buckets.retain(|network, bucket| {
            network.is_none()
                || refilled(Some(bucket), per_address, window) < f64::from(per_address)
        });
        let key = Some(network.to_string());
        let all = refilled(self.buckets.get(&None), limits.new_per_hour, hour);
        let own = refilled(self.buckets.get(&key), per_address, window);
        if all < 1.0 || own < 1.0 {
            return false;
        }
        self.buckets.insert(None, (all - 1.0, now));
        self.buckets.insert(key, (own - 1.0, now));
        true
    }
}

/// An IPv6 network counts as one address.
fn network_of(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("{:x}/64", u128::from(ip) >> 64),
    }
}

/// How often a player may read and write.
struct Budget {
    reads: f64,
    writes: f64,
    bytes: f64,
    at: Instant,
}

impl Budget {
    fn charge(&mut self, op: Op, bytes: usize, limit: usize, now: Instant) -> bool {
        let elapsed = now.duration_since(self.at).as_secs_f64();
        let (limit, most) = (limit as f64, limit as f64 * 2.0);
        self.at = now;
        self.reads = (self.reads + elapsed * 20.0).min(60.0);
        self.writes = (self.writes + elapsed * 2.0).min(10.0);
        self.bytes = (self.bytes + elapsed * limit / 2.0).min(most);
        if !op.mutates() {
            let enough = self.reads >= 1.0;
            self.reads -= f64::from(u8::from(enough));
            return enough;
        }
        let bytes = (bytes as f64).min(most);
        let enough = self.writes >= 1.0 && self.bytes >= bytes;
        if enough {
            self.writes -= 1.0;
            self.bytes -= bytes;
        }
        enough
    }
}

// ---- the service

/// Whom an answer is for; given back with it. Not an address: that may change meanwhile.
pub type Ticket = u64;

enum Work {
    Request {
        ticket: Ticket,
        owner: String,
        network: String,
        op: Op,
        id: u16,
        body: Body,
        limits: Limits,
        /// Given back once the answer is there.
        _busy: Busy,
    },
    /// The player has left.
    Forget(String),
    /// Removes what nobody has used since then.
    Expire(i64),
}

/// Shared by the threads.
struct Shared {
    backend: Backend,
    bytes: AtomicI64,
    records: AtomicI64,
    newcomers: Mutex<Newcomers>,
    /// Requests waiting, by lane.
    waiting: [AtomicUsize; LANES],
    replies: Sender<(Ticket, Vec<u8>)>,
}

pub struct Storage {
    shared: Arc<Shared>,
    lanes: Vec<(Sender<Work>, JoinHandle<()>)>,
    replies: Receiver<(Ticket, Vec<u8>)>,
    budgets: HashMap<String, Budget>,
    next_expiry: Instant,
    disk: Disk,
}

fn lane_of(key: &str) -> usize {
    u32::from_str_radix(&key[..8], 16).unwrap_or(0) as usize % LANES
}

impl Storage {
    /// `folder` is where files go; `backend` is `file` or `memory`.
    pub fn open(backend: &str, folder: &Path) -> io::Result<Self> {
        let backend = match backend.trim().to_ascii_lowercase().as_str() {
            "" | "file" => Backend::open_files(folder)?,
            "memory" => Backend::Memory(Mutex::default()),
            other => {
                let message = format!(
                    "No storage backend named '{other}' is registered. Registered: file, memory."
                );
                return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
            }
        };
        let known = backend.list()?;
        let (sender, replies) = channel();
        let shared = Arc::new(Shared {
            backend,
            bytes: AtomicI64::new(known.iter().map(|(_, bytes, _)| bytes).sum()),
            records: AtomicI64::new(known.len() as i64),
            newcomers: Mutex::default(),
            waiting: Default::default(),
            replies: sender,
        });
        let mut lanes = Vec::new();
        for number in 0..LANES {
            let (work, jobs) = channel();
            let mut lane = Lane {
                number,
                shared: Arc::clone(&shared),
                cache: VecDeque::new(),
            };
            let thread = std::thread::Builder::new().name(format!("storage-{number}"));
            lanes.push((work, thread.spawn(move || lane.run(&jobs))?));
        }
        info!("Player storage on: {} players stored.", known.len());
        Ok(Self {
            shared,
            lanes,
            replies,
            budgets: HashMap::new(),
            next_expiry: Instant::now() + FIRST_EXPIRY,
            disk: Disk::new(),
        })
    }

    /// Queues a request; its answer comes from [`Self::next_reply`]. The error is the answer.
    pub fn submit(
        &mut self,
        ticket: Ticket,
        address: IpAddr,
        owner: &str,
        request: Request,
        limits: Limits,
    ) -> Result<(), Status> {
        if owner.is_empty() || owner.len() > MAX_OWNER {
            return Err(Status::Denied);
        }
        let now = Instant::now();
        if self.budgets.len() > MAX_BUDGETS {
            let recent = |at: Instant| now.duration_since(at) < Duration::from_secs(60);
            self.budgets.retain(|_, budget| recent(budget.at));
        }
        let limit = limits.bytes_per_player;
        let budget = self.budgets.entry(owner.into()).or_insert(Budget {
            reads: 60.0,
            writes: 10.0,
            bytes: limit as f64 * 2.0,
            at: now,
        });
        // What cannot be read counts as a cheap question.
        let (op, bytes) = match &request.body {
            Some(body) => (request.op, body.value.len()),
            None => (Op::Usage, 0),
        };
        if !budget.charge(op, bytes, limit, now) {
            return Err(Status::RateLimited);
        }
        let body = request.body.ok_or(Status::Invalid)?;
        let lane = lane_of(&owner_key(owner));
        if self.shared.waiting[lane].fetch_add(1, Relaxed) >= LANE_QUEUE {
            self.shared.waiting[lane].fetch_sub(1, Relaxed);
            return Err(Status::Busy);
        }
        let work = Work::Request {
            ticket,
            owner: owner.into(),
            network: network_of(address),
            op,
            id: request.id,
            body,
            limits,
            _busy: Busy::new(),
        };
        let sent = self.lanes[lane].0.send(work);
        sent.map_err(|_| Status::Unavailable)
    }

    pub fn next_reply(&mut self) -> Option<(Ticket, Vec<u8>)> {
        if !self.disk.is_done() {
            return None;
        }
        let reply = self.replies.try_recv().ok()?;
        self.disk.start_next();
        Some(reply)
    }

    pub fn forget(&self, owner: &str) {
        let key = owner_key(owner);
        let _ = self.lanes[lane_of(&key)].0.send(Work::Forget(key));
    }

    /// Now and then removes records unused for `days`; zero or less keeps them.
    pub fn expire(&mut self, days: i32, now: Instant) {
        if now < self.next_expiry {
            return;
        }
        self.next_expiry = now + EXPIRY_INTERVAL;
        if days > 0 {
            let idle = i64::from(days.min(36500)) * 86_400_000;
            let before = now_milliseconds() - idle - TOUCH_INTERVAL.as_millis() as i64;
            for (lane, _) in &self.lanes {
                let _ = lane.send(Work::Expire(before));
            }
        }
    }
}

impl Drop for Storage {
    /// Finishes what is queued, so nothing saved is lost.
    fn drop(&mut self) {
        for (work, thread) in self.lanes.drain(..) {
            drop(work);
            let _ = thread.join();
        }
    }
}

/// An answer to a request without a visit to the storage.
pub fn refusal(op: Op, id: u16, status: Status, limit: usize) -> Vec<u8> {
    build_reply(op, id, status, limit, &Answer::default())
}

struct Entry {
    key: String,
    record: Record,
    /// Bytes in the backend; 0 if nothing is stored.
    stored: usize,
    touched: i64,
}

/// One thread and the records it looks after. A record always belongs to the same one.
struct Lane {
    number: usize,
    shared: Arc<Shared>,
    /// Lately used records, the latest first.
    cache: VecDeque<Entry>,
}

impl Lane {
    fn run(&mut self, jobs: &Receiver<Work>) {
        while let Ok(work) = jobs.recv() {
            match work {
                Work::Request {
                    ticket,
                    owner,
                    network,
                    op,
                    id,
                    body,
                    limits,
                    _busy,
                } => {
                    self.shared.waiting[self.number].fetch_sub(1, Relaxed);
                    let key = owner_key(&owner);
                    let mut answer = Answer::default();
                    let done = self.answer(&key, &owner, &network, op, &body, limits, &mut answer);
                    let status = done.unwrap_or_else(|e| {
                        error!("Player storage failed: {e}");
                        self.cache.retain(|entry| entry.key != key);
                        answer = Answer::default();
                        Status::Unavailable
                    });
                    let limit = limits.bytes_per_player;
                    let reply = build_reply(op, id, status, limit, &answer);
                    let _ = self.shared.replies.send((ticket, reply));
                }
                Work::Forget(key) => self.cache.retain(|entry| entry.key != key),
                Work::Expire(before) => {
                    if let Err(e) = self.expire(before) {
                        error!("Player storage could not remove idle data: {e}");
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer(
        &mut self,
        key: &str,
        owner: &str,
        network: &str,
        op: Op,
        body: &Body,
        limits: Limits,
        answer: &mut Answer,
    ) -> io::Result<Status> {
        self.load(key, owner)?;
        let entry = &self.cache[0];
        let (record, stored) = (&entry.record, entry.stored);
        answer.used = record.used;
        let next = if op.mutates() {
            let mut next = record.clone();
            match next.change(op, body, limits.bytes_per_player) {
                Ok(true) => Some(next),
                Ok(false) => None,
                Err(status) => {
                    self.touch()?;
                    return Ok(status);
                }
            }
        } else {
            None
        };
        let Some(mut next) = next else {
            let status = match (op, record.get(body)) {
                (Op::Get, None) => Status::NotFound,
                (Op::Get, Some(value)) => {
                    answer.value.clone_from(value);
                    Status::Ok
                }
                (Op::Keys, _) => {
                    let entries = record.scopes.get(&body.scope);
                    answer.keys = entries
                        .into_iter()
                        .flat_map(|e| e.keys().cloned())
                        .collect();
                    Status::Ok
                }
                _ => Status::Ok,
            };
            self.touch()?;
            return Ok(status);
        };
        let shared = Arc::clone(&self.shared);
        next.revision = match stored {
            0 => i64::from(rand::random::<u32>()) + 1,
            _ => record.revision + 1,
        };
        let data = next.build();
        let size = if next.scopes.is_empty() {
            0
        } else {
            data.len()
        };
        let records = i64::from(size > 0) - i64::from(stored > 0);
        let bytes = size as i64 - stored as i64;
        let growth = bytes + records * RECORD_OVERHEAD;
        let used = shared.bytes.load(Relaxed) + shared.records.load(Relaxed) * RECORD_OVERHEAD;
        if growth > 0 && used + growth > limits.total_bytes {
            self.touch()?;
            return Ok(Status::Full);
        }
        if records > 0 {
            let mut newcomers = shared.newcomers.lock().map_err(poisoned)?;
            if !newcomers.admit(network, &limits, Instant::now()) {
                return Ok(Status::RateLimited);
            }
        }
        if size == 0 {
            shared.backend.delete(key)?;
        } else {
            shared.backend.save(key, data)?;
        }
        shared.bytes.fetch_add(bytes, Relaxed);
        shared.records.fetch_add(records, Relaxed);
        answer.used = next.used;
        let entry = &mut self.cache[0];
        (entry.record, entry.stored, entry.touched) = (next, size, now_milliseconds());
        Ok(Status::Ok)
    }

    /// Brings a player's record to the front of the cache.
    fn load(&mut self, key: &str, owner: &str) -> io::Result<()> {
        let known = self.cache.iter().position(|entry| entry.key == key);
        if let Some(entry) = known.and_then(|index| self.cache.remove(index)) {
            self.cache.push_front(entry);
            return Ok(());
        }
        let mut entry = Entry {
            key: key.into(),
            record: Record::new(owner),
            stored: 0,
            touched: 0,
        };
        if let Some((data, used)) = self.shared.backend.load(key)? {
            if let Some(record) = Record::parse(&data, owner) {
                (entry.record, entry.stored, entry.touched) = (record, data.len(), used);
            } else {
                self.shared.backend.quarantine(key)?;
                self.shared.bytes.fetch_sub(data.len() as i64, Relaxed);
                self.shared.records.fetch_sub(1, Relaxed);
                error!("Player storage record {key} failed its integrity check and was set aside; that player starts again from empty storage.");
            }
        }
        self.cache.push_front(entry);
        let mut bytes: usize = self.cache.iter().map(|entry| entry.stored).sum();
        while bytes > LANE_CACHE && self.cache.len() > 1 {
            bytes -= self.cache.pop_back().map_or(0, |entry| entry.stored);
        }
        Ok(())
    }

    /// The record at the front was used.
    fn touch(&mut self) -> io::Result<()> {
        let entry = &mut self.cache[0];
        let now = now_milliseconds();
        if entry.stored > 0 && now - entry.touched >= TOUCH_INTERVAL.as_millis() as i64 {
            entry.touched = now;
            if let Err(e) = self.shared.backend.touch(&entry.key) {
                warn!(
                    "Player storage could not record a use of {}: {e}",
                    entry.key
                );
            }
        }
        Ok(())
    }

    fn expire(&mut self, before: i64) -> io::Result<()> {
        let (mut records, mut bytes) = (0, 0);
        for (key, size, used) in self.shared.backend.list()? {
            if used >= before || lane_of(&key) != self.number {
                continue;
            }
            self.shared.backend.delete(&key)?;
            self.cache.retain(|entry| entry.key != key);
            self.shared.bytes.fetch_sub(size, Relaxed);
            self.shared.records.fetch_sub(1, Relaxed);
            records += 1;
            bytes += size;
        }
        if records > 0 {
            info!("Player storage removed the data of {records} players ({bytes} bytes) that nobody had used for a long time.");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        bytes_per_player: 1000,
        total_bytes: 1 << 20,
        new_per_address: 4,
        new_window: Duration::from_secs(3600),
        new_per_hour: 60,
    };

    fn request(op: Op, scope: &str, key: &str, value: &[u8]) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(op as u8);
        w.put_u16(9);
        let mut blob = |data: &[u8]| {
            w.put_u16(data.len() as u16);
            w.put_bytes(data);
        };
        blob(scope.as_bytes());
        if matches!(op, Op::Get | Op::Set | Op::Delete) {
            blob(key.as_bytes());
        }
        if op == Op::Set {
            blob(value);
        }
        w.into_vec()
    }

    /// Status, bytes used and what follows.
    fn ask(
        storage: &mut Storage,
        owner: &str,
        message: &[u8],
        limits: Limits,
    ) -> (u8, i32, Vec<u8>) {
        storage.budgets.clear();
        let request = Request::read(message).unwrap();
        let reply = match storage.submit(1, [10, 0, 0, 1].into(), owner, request, limits) {
            Ok(()) => storage.replies.recv().unwrap().1,
            Err(status) => refusal(Op::Get, 9, status, 0),
        };
        let used = i32::from_le_bytes(reply[4..8].try_into().unwrap());
        (reply[3], used, reply[12..].to_vec())
    }

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!("basis-storage-{:x}", rand::random::<u64>()))
    }

    #[test]
    fn values_survive_a_restart_and_belong_to_one_player() {
        let folder = scratch();
        let mut storage = Storage::open("file", &folder).unwrap();
        assert!(
            Storage::open("file", &folder).is_err(),
            "one server at a time"
        );
        let mut say = |owner: &str, op, key: &str, value: &[u8]| {
            let message = request(op, "game", key, value);
            ask(&mut storage, owner, &message, LIMITS)
        };
        assert_eq!(say("a", Op::Get, "score", &[]), (1, 0, vec![]));
        // [3 + scope] + [3 + key + value]
        assert_eq!(say("a", Op::Set, "score", &[1, 2]), (0, 17, vec![]));
        assert_eq!(say("a", Op::Set, "b", &[]), (0, 21, vec![]));
        assert_eq!(say("b", Op::Get, "score", &[]).0, 1);
        assert_eq!(say("a", Op::Set, "big", &[0; 990]), (3, 21, vec![]));
        drop(storage);
        let mut storage = Storage::open("file", &folder).unwrap();
        let mut say = |op, key: &str| {
            let message = request(op, "game", key, &[]);
            ask(&mut storage, "a", &message, LIMITS)
        };
        assert_eq!(say(Op::Get, "score"), (0, 21, vec![2, 0, 1, 2]));
        let keys = [&[2, 0, 1, 0][..], b"b", &[5, 0], b"score"].concat();
        assert_eq!(say(Op::Keys, ""), (0, 21, keys));
        assert_eq!(say(Op::Usage, ""), (0, 21, vec![]));
        assert_eq!(say(Op::Delete, "b"), (0, 17, vec![]));
        assert_eq!(say(Op::Delete, "b").0, 1);
        assert_eq!(say(Op::Clear, ""), (0, 0, vec![]));
        assert_eq!(storage.shared.records.load(Relaxed), 0);
        assert!(storage.shared.backend.files("bsr").unwrap().is_empty());
        drop(storage);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn damaged_files_are_set_aside() {
        let folder = scratch();
        let mut storage = Storage::open("file", &folder).unwrap();
        let set = request(Op::Set, "s", "k", &[1]);
        assert_eq!(ask(&mut storage, "a", &set, LIMITS).0, 0);
        drop(storage);
        let mut storage = Storage::open("file", &folder).unwrap();
        let file = storage.shared.backend.files("bsr").unwrap().remove(0);
        let mut data = fs::read(&file).unwrap();
        data[20] ^= 1;
        fs::write(&file, data).unwrap();
        let get = request(Op::Get, "s", "k", &[]);
        assert_eq!(ask(&mut storage, "a", &get, LIMITS).0, 1);
        assert!(!file.exists());
        assert_eq!(storage.shared.bytes.load(Relaxed), 0);
        drop(storage);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_server_is_not_filled_by_newcomers() {
        let mut storage = Storage::open("memory", Path::new("")).unwrap();
        let set = request(Op::Set, "s", "k", &[1]);
        let answers: Vec<u8> = (0..6)
            .map(|n| ask(&mut storage, &format!("p{n}"), &set, LIMITS).0)
            .collect();
        assert_eq!(answers, [0, 0, 0, 0, 4, 4]);
        assert_eq!(ask(&mut storage, "p0", &set, LIMITS).0, 0, "not new");
        let small = Limits {
            total_bytes: 5 * RECORD_OVERHEAD,
            new_per_address: 100,
            ..LIMITS
        };
        assert_eq!(ask(&mut storage, "p7", &set, small).0, 3);
    }

    #[test]
    fn players_may_not_ask_too_often() {
        let mut storage = Storage::open("memory", Path::new("")).unwrap();
        let mut submit = |op| {
            let request = Request::read(&request(op, "s", "k", &[])).unwrap();
            storage.submit(1, [10, 0, 0, 1].into(), "a", request, LIMITS)
        };
        for _ in 0..10 {
            assert_eq!(submit(Op::Set), Ok(()));
        }
        assert_eq!(submit(Op::Set), Err(Status::RateLimited));
        assert_eq!(submit(Op::Get), Ok(()));
    }

    #[test]
    fn unused_records_go() {
        let mut storage = Storage::open("memory", Path::new("")).unwrap();
        let set = request(Op::Set, "s", "k", &[1]);
        ask(&mut storage, "a", &set, LIMITS);
        let expire = |storage: &mut Storage, before| {
            for (lane, _) in &storage.lanes {
                lane.send(Work::Expire(before)).unwrap();
            }
        };
        let get = request(Op::Get, "s", "k", &[]);
        expire(&mut storage, now_milliseconds() - 1000);
        assert_eq!(ask(&mut storage, "a", &get, LIMITS).0, 0);
        expire(&mut storage, now_milliseconds() + 1000);
        assert_eq!(ask(&mut storage, "a", &get, LIMITS).0, 1);
    }

    #[test]
    fn requests_must_be_complete_and_names_visible() {
        let whole = request(Op::Set, "s", "k", &[1]);
        assert!(Request::read(&whole[..2]).is_none());
        for length in 3..whole.len() {
            assert!(Request::read(&whole[..length]).unwrap().body.is_none());
        }
        assert!(Request::read(&[&whole[..], &[0]].concat())
            .unwrap()
            .body
            .is_none());
        assert!(Request::read(&[6, 0, 0]).is_none());
        for name in [
            "",
            " a",
            "a ",
            "a\nb",
            "a\u{200B}",
            "\u{2028}",
            &"x".repeat(65),
        ] {
            assert!(!is_name(name), "{name:?}");
        }
        assert!(is_name("a b") && is_name("\u{1F600}") && is_name(&"x".repeat(64)));
    }

    #[test]
    fn records_must_be_intact() {
        let mut record = Record::new("me");
        for key in ["a", "b"] {
            let body = Body {
                scope: "s".into(),
                key: key.into(),
                value: vec![7; 3],
            };
            record.change(Op::Set, &body, 1000).unwrap();
        }
        let data = record.build();
        assert_eq!(data.len(), 18 + 2 + 2 + record.used + HASH_BYTES);
        assert_eq!(Record::parse(&data, "me"), Some(record));
        assert_eq!(Record::parse(&data, "you"), None);
        for at in 0..data.len() {
            let mut broken = data.clone();
            broken[at] ^= 1;
            assert_eq!(Record::parse(&broken, "me"), None, "byte {at}");
        }
    }
}
