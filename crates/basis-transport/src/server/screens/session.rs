//! One shared screen, and what the messages about it look like.

use super::*;

pub(super) const START: u8 = 0;
pub(super) const STOP: u8 = 1;
pub(super) const POSE: u8 = 2;
pub(super) const WATCH: u8 = 3;
pub(super) const KEYFRAME: u8 = 4;
pub(super) const INFO: u8 = 5;
pub(super) const LOCK: u8 = 6;
pub(super) const MOVE: u8 = 7;
pub(super) const ACCEPTED: u8 = 10;
pub(super) const REFUSED: u8 = 11;
pub(super) const ANNOUNCE: u8 = 12;
pub(super) const ENDED: u8 = 13;
pub(super) const VIEWERS: u8 = 16;
pub(super) const POLICY: u8 = 17;
pub(super) const CONGESTION: u8 = 18;

pub(super) const NO_PERMISSION: u8 = 1;
pub(super) const TOO_MANY: u8 = 2;
pub(super) const INVALID: u8 = 3;
pub(super) const LOCKED: u8 = 4;

pub(super) const POSE_BYTES: usize = 32;
pub(super) const MAX_TITLE: usize = 64;
pub(super) const MAX_DIMENSION: u16 = 4096;
pub(super) const MAX_CHUNK: usize = 1100;
pub(super) const MAX_FRAME: usize = 4 * 1024 * 1024;
pub(super) const REORDER_FRAMES: u32 = 64;
/// Packets waiting for one viewer before they miss frames.
pub(super) const VIEWER_QUEUE: usize = 400;
pub(super) const KEY_REQUEST_INTERVAL: Duration = Duration::from_millis(500);
pub(super) const CONGESTION_INTERVAL: Duration = Duration::from_millis(250);
/// The pieces of a frame are spread over these, so one lost packet does not hold up the others.
pub(super) const VIDEO_LANES: [u8; 3] = [61, 62, 63];
pub(super) const AUDIO_LANE: u8 = 63;

/// Bytes a stream may use: two seconds' worth of the allowed rate.
#[derive(Default)]
pub(super) struct Budget(pub(super) Option<Bucket>);

impl Budget {
    /// `rate` in bytes per second; zero or less means no limit.
    pub(super) fn take(&mut self, rate: f64, bytes: usize, now: Instant) -> bool {
        if rate <= 0.0 {
            return true;
        }
        let burst = rate * 2.0;
        let bucket = self.0.get_or_insert(Bucket::new(burst, now));
        let bucket = bucket.refill(burst, now, |seconds| seconds * rate);
        bucket.take(bytes as f64)
    }
}

/// Who gets the pieces of a frame, decided when its first one arrives.
#[derive(Default)]
pub(super) struct Route {
    pub(super) sequence: u32,
    pub(super) cancelled: bool,
    pub(super) targets: Vec<u16>,
}

pub(in crate::server) struct Session {
    /// Size, frame rate and title as clients read them, and where the screen is.
    pub(super) info: Vec<u8>,
    pub(super) pose: Vec<u8>,
    /// Viewers, and whether each has to wait for a whole picture.
    pub(super) viewers: HashMap<u16, bool>,
    pub(super) ingress: Budget,
    pub(super) egress: Budget,
    pub(super) key_requested: Option<Instant>,
    pub(super) dropping: bool,
    pub(super) routes: HashMap<u32, Route>,
    pub(super) newest: Option<u32>,
    pub(super) congestion: Option<(Instant, u16)>,
}

pub(super) struct Chunk {
    pub(super) sequence: u32,
    pub(super) audio: bool,
    pub(super) is_key: bool,
    pub(super) index: u16,
}

impl Chunk {
    pub(super) fn read(data: &[u8]) -> Option<Self> {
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
pub(super) fn read_info(r: &mut Reader<'_>) -> Option<Vec<u8>> {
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
pub(super) fn read_pose(r: &mut Reader<'_>) -> Option<Vec<u8>> {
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

pub(super) fn control(op: u8, body: &[u8]) -> Vec<u8> {
    [&CONTROL_ID.to_le_bytes()[..], &[op], body].concat()
}

pub(super) fn announcement(sharer: u16, session: &Session) -> Vec<u8> {
    let sharer = sharer.to_le_bytes();
    control(
        ANNOUNCE,
        &[&sharer[..], &session.info, &session.pose].concat(),
    )
}

/// Gives up on the frame a chunk belongs to. Whether its viewers need a whole picture now.
pub(super) fn drop_chunk(session: &mut Session, chunk: &Chunk) -> bool {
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
