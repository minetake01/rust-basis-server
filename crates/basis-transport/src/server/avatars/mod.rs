//! Avatar poses and avatar changes. Players near each other get every pose in full quality, those
//! further away fewer and smaller ones: a port of C# `BasisServerReductionSystemEvents`.

pub(super) mod bundles;

use super::*;
use crate::crew::Crew;
use basis_avatar::delta;
use bundles::{pack, Bundling, Message, Totals};

/// The poses of everybody.
pub(super) struct Avatars {
    pub movements: HashMap<u16, Movement>,
    pub next_poses: Instant,
    started: Instant,
    sharing: Crew,
    /// How small bundles have got lately, see [`Bundling`].
    ratio: f32,
    pub totals: Totals,
}

impl Default for Avatars {
    fn default() -> Self {
        Self {
            movements: HashMap::new(),
            next_poses: Instant::now(),
            started: Instant::now(),
            sharing: Crew::default(),
            ratio: 0.6,
            totals: Totals::default(),
        }
    }
}

/// While a player barely moves, keyframes become rarer.
const SMALL_DELTA_BYTES: usize = 40;
const SMALL_DELTAS_TO_STRETCH: u32 = 4;
const NACK_INTERVAL: Duration = Duration::from_secs(1);
/// How often poses go out.
const TICK: Duration = Duration::from_millis(12);

/// For how long the distance between two players is taken to stay the same, in the units of
/// [`Round::now`]. C# only measures it every 125 ticks, which is more than a second.
const DISTANCE_HOLDS: u32 = 2500;

/// What a receiver can build on, and how far its distance to the player counts.
#[derive(Clone, Copy, Default)]
struct Known {
    /// The keyframe it got last: its generation and quality.
    keyframe: u32,
    quality: Option<AvatarQuality>,
    /// Whether the distance to the player counts yet. C# measures distances now and then, so what
    /// a receiver gets first is always the smallest version.
    measured: bool,
}

/// What each receiver has got of a player's poses, by its id; ids are given out from zero on. There
/// is an entry for each pair of players, and all are looked at many times a second. What that takes
/// lies in lists of its own, which the processor can go through many at a time.
#[derive(Default)]
struct Deliveries {
    /// The latest generation it has got.
    seen: Vec<u32>,
    /// When, see [`Round::now`].
    sent: Vec<u32>,
    /// How long after `sent` to look again, at the earliest. Zero: at once.
    rest: Vec<u16>,
    known: Vec<Known>,
}

impl Deliveries {
    /// Makes room for ids below `count`.
    fn reach(&mut self, count: usize) {
        if count > self.seen.len() {
            self.seen.resize(count, 0);
            self.sent.resize(count, 0);
            self.rest.resize(count, 0);
            self.known.resize(count, Known::default());
        }
    }

    /// As if this receiver had got nothing yet.
    fn reset(&mut self, receiver: u16, measured: bool) {
        let index = usize::from(receiver);
        self.reach(index + 1);
        (self.seen[index], self.sent[index], self.rest[index]) = (0, 0, 0);
        self.known[index] = Known {
            measured,
            ..Known::default()
        };
    }

    /// Gives `found` everybody who lacks this generation and need not wait. Says whether somebody
    /// else lacks it.
    fn look(&self, generation: u32, now: u32, mut found: impl FnMut(usize)) -> bool {
        const BLOCK: usize = 64;
        let mut others = false;
        let lists = self.seen.chunks(BLOCK).zip(self.sent.chunks(BLOCK));
        for (block, ((seen, sent), rest)) in lists.zip(self.rest.chunks(BLOCK)).enumerate() {
            let mut hits = [false; BLOCK];
            let (mut any, mut waiting) = (false, false);
            let entries = seen.iter().zip(sent).zip(rest);
            for (hit, ((seen, sent), rest)) in hits.iter_mut().zip(entries) {
                let lacks = *seen < generation;
                let rested = now.wrapping_sub(*sent) >= u32::from(*rest);
                *hit = lacks & rested;
                any |= lacks & rested;
                waiting |= lacks & !rested;
            }
            others |= waiting;
            if any {
                let hits = hits.iter().enumerate().filter(|(_, hit)| **hit);
                hits.for_each(|(index, _)| found(block * BLOCK + index));
            }
        }
        others
    }
}

/// The poses of one player.
pub(super) struct Movement {
    pose: Pose,
    last_received: u8,
    sequence: u8,
    /// Counts poses, starting at 1.
    generation: u32,
    keyframe: Pose,
    keyframe_sequence: u8,
    keyframe_generation: u32,
    keyframe_at: Instant,
    /// The current pose as a delta to the keyframe, in full quality.
    change: Option<Vec<u8>>,
    small_deltas: u32,
    stretch: u32,
    /// Channels and encoded messages of the current keyframe and pose, by quality.
    keyframe_messages: [Option<(u8, Vec<u8>)>; 4],
    delta_messages: [Option<(u8, Vec<u8>)>; 4],
    deliveries: Deliveries,
    /// When to look who is due for the current pose; `None` if everyone has it.
    due: Option<Instant>,
    /// The client's last full pose with its sequence, which its deltas refer to.
    uplink: Option<(u8, Vec<u8>)>,
    last_nack: Option<Instant>,
}

impl Movement {
    pub(super) fn new(pose: Pose) -> Self {
        let now = Instant::now();
        Self {
            keyframe: pose.clone(),
            pose,
            last_received: 0,
            sequence: 0,
            generation: 1,
            keyframe_sequence: 0,
            keyframe_generation: 1,
            keyframe_at: now,
            change: None,
            small_deltas: 0,
            stretch: 0,
            keyframe_messages: Default::default(),
            delta_messages: Default::default(),
            deliveries: Deliveries::default(),
            due: Some(now),
            uplink: None,
            last_nack: None,
        }
    }

    /// Takes in a pose; `false` if it is older than the current one.
    fn update(&mut self, sequence: u8, pose: Pose, full: bool, c: &ServerConfig) -> bool {
        let ahead = sequence.wrapping_sub(self.last_received);
        if ahead == 0 || ahead >= 128 {
            return false;
        }
        let now = Instant::now();
        self.last_received = sequence;
        self.sequence = self.sequence.wrapping_add(1);
        self.generation += 1;
        self.pose = pose;
        self.delta_messages = Default::default();
        self.change = None;
        self.due = Some(now);
        let age = now.duration_since(self.keyframe_at).as_millis() as i64;
        let fresh = !full && c.delta_compression && age < self.keyframe_interval(self.stretch, c);
        let high = AvatarQuality::High;
        let change = fresh
            .then(|| delta::build(&self.keyframe.payload, &self.pose.payload, high))
            .flatten()
            .filter(|change| change.len() < high.payload_size());
        let Some(change) = change else {
            if fresh {
                (self.stretch, self.small_deltas) = (0, 0);
            }
            self.keyframe = self.pose.clone();
            self.keyframe_sequence = self.sequence;
            self.keyframe_generation = self.generation;
            self.keyframe_at = now;
            self.keyframe_messages = Default::default();
            return true;
        };
        if change.len() > SMALL_DELTA_BYTES {
            (self.stretch, self.small_deltas) = (0, 0);
        } else if self.keyframe_interval(self.stretch + 1, c)
            != self.keyframe_interval(self.stretch, c)
        {
            self.small_deltas += 1;
            if self.small_deltas >= SMALL_DELTAS_TO_STRETCH {
                self.small_deltas = 0;
                self.stretch += 1;
            }
        }
        self.change = Some(change);
        true
    }

    fn keyframe_interval(&self, stretch: u32, c: &ServerConfig) -> i64 {
        let base = i64::from(c.delta_keyframe_interval_ms);
        let most = i64::from(c.delta_keyframe_max_interval_ms);
        if most <= base {
            return base;
        }
        (base << stretch.min(8)).min(most)
    }

    pub(super) fn snapshot(&self, quality: AvatarQuality, c: &ServerConfig) -> (Vec<u8>, Vec<u8>) {
        reduce(&self.pose, quality, c)
    }

    /// Prepares the current pose for a receiver. Says whether as a delta, and which generation that
    /// brings it to.
    fn encode(
        &mut self,
        sender: u16,
        quality: AvatarQuality,
        known: Option<(u32, AvatarQuality)>,
        c: &ServerConfig,
    ) -> (bool, u32) {
        let index = quality as usize;
        if self.generation != self.keyframe_generation
            && known == Some((self.keyframe_generation, quality))
        {
            self.delta_messages[index].get_or_insert_with(|| {
                let (after, additional) = reduce(&self.pose, quality, c);
                let known = self
                    .change
                    .as_ref()
                    .filter(|_| quality == AvatarQuality::High);
                let change = known.cloned().unwrap_or_else(|| {
                    let (before, _) = reduce(&self.keyframe, quality, c);
                    delta::build(&before, &after, quality).unwrap_or_default()
                });
                let sequences = (self.sequence, self.keyframe_sequence);
                let message = build_delta_relay(sender, quality, sequences, &change, &additional);
                (DELTA_AVATAR_CHANNEL, message)
            });
            return (true, self.generation);
        }
        self.keyframe_messages[index].get_or_insert_with(|| {
            let (payload, additional) = reduce(&self.keyframe, quality, c);
            let channel = avatar_channel(quality, !additional.is_empty(), sender);
            let sequence = self.keyframe_sequence;
            let message = build_avatar_relay(sender, sequence, &payload, &additional);
            (channel, message)
        });
        (false, self.keyframe_generation)
    }

    /// What [`Self::encode`] has prepared.
    fn message(&self, delta: bool, quality: AvatarQuality) -> Option<&(u8, Vec<u8>)> {
        let messages = if delta {
            &self.delta_messages
        } else {
            &self.keyframe_messages
        };
        messages[quality as usize].as_ref()
    }

    /// Who is due for a pose of this player now.
    fn share(&mut self, sender: u16, origin: Option<[f32; 3]>, round: &Round<'_>) -> Vec<Pending> {
        let c = round.config;
        let full = round.full_quality.contains(&sender);
        let generation = self.generation;
        self.deliveries.reach(round.places.len());
        // Nobody gets their own pose.
        self.deliveries.seen[usize::from(sender)] = u32::MAX;
        if full {
            self.deliveries.rest.fill(0);
        }
        let mut due = Vec::new();
        let found = |receiver| due.push(receiver);
        let mut waiting = self.deliveries.look(generation, round.now, found);
        let mut out = Vec::with_capacity(due.len());
        for receiver in due {
            let place = round.places.get(receiver).copied().flatten();
            let Some(index) = place.map(|place| place as usize) else {
                // Nobody has this id now. Whoever gets it starts anew.
                self.deliveries.seen[receiver] = u32::MAX;
                continue;
            };
            let (id, position) = round.receivers[index];
            if round.p2p.is_offloaded(sender, id) {
                continue;
            }
            let known = self.deliveries.known[receiver];
            let (quality, interval, wait) = if full {
                (AvatarQuality::High, 0, 0)
            } else if !known.measured {
                (AvatarQuality::VeryLow, 0, 0)
            } else {
                let meters = match (origin, position) {
                    (Some(a), Some(b)) => distance(a, b),
                    _ => 0.0,
                };
                let interval = interval_at(meters, c);
                (quality_at(meters, c), interval, duration(interval, c))
            };
            let passed = round.now.wrapping_sub(self.deliveries.sent[receiver]);
            // Zero: it has not got any yet, or asked for another one.
            if self.deliveries.rest[receiver] > 0 && passed < wait {
                self.deliveries.rest[receiver] = wait.min(passed + DISTANCE_HOLDS) as u16;
                waiting = true;
                continue;
            }
            let base = known.quality.filter(|_| !full);
            let base = base.map(|quality| (known.keyframe, quality));
            let (delta, seen) = self.encode(sender, quality, base, c);
            self.deliveries.seen[receiver] = seen;
            self.deliveries.sent[receiver] = round.now;
            self.deliveries.rest[receiver] = wait.clamp(1, DISTANCE_HOLDS) as u16;
            self.deliveries.known[receiver] = Known {
                keyframe: self.keyframe_generation,
                quality: Some(quality),
                measured: true,
            };
            waiting |= seen < generation;
            out.push(Pending {
                receiver: index,
                delta,
                quality,
                interval,
            });
        }
        self.due = waiting.then_some(round.at);
        out
    }

    pub(super) fn forget(&mut self, receiver: u16) {
        self.deliveries.reset(receiver, false);
    }

    /// Somebody new needs the pose even if the player stands still.
    pub(super) fn show_to_newcomer(&mut self, newcomer: u16) {
        self.forget(newcomer);
        self.due = Some(Instant::now());
    }
}

/// A pose somebody is due for.
struct Pending {
    /// Index in [`Round::receivers`].
    receiver: usize,
    delta: bool,
    quality: AvatarQuality,
    /// Goes into the message, which is otherwise the same for everybody.
    interval: u8,
}

/// What it takes to tell who is due.
struct Round<'a> {
    at: Instant,
    /// The same in units of 0.1 ms, which starts over after some days. Only differences count.
    now: u32,
    /// Everybody, and where they are.
    receivers: Vec<(u16, Option<[f32; 3]>)>,
    /// Where each id is in `receivers`.
    places: Vec<Option<u32>>,
    full_quality: &'a HashSet<u16>,
    p2p: &'a basis_p2p::Broker,
    config: &'a ServerConfig,
}

/// C# `BundleMtuHeadroom`: what a bundle leaves free of a packet.
const BUNDLE_HEADROOM: usize = 32;

/// How to bundle, if at all. The largest size depends on the receiver.
fn bundling(c: &ServerConfig, ratio: f32) -> Option<Bundling> {
    c.bundle_compression.then(|| Bundling {
        min_messages: c.bundle_min_messages.max(1) as usize,
        min_bytes: c.bundle_min_bytes.max(0) as usize,
        max_bytes: 0,
        ratio,
        zstd: bundle::Zstd {
            enabled: c.bundle_zstd && c.bundle_zstd_max_shed >= 0,
            deltas: c.bundle_zstd_deltas,
            level: c.bundle_zstd_level,
        },
    })
}

/// A pose in `quality`, and what comes with it from avatar scripts.
fn reduce(pose: &Pose, quality: AvatarQuality, c: &ServerConfig) -> (Vec<u8>, Vec<u8>) {
    let payload = repack::repack_high(&pose.payload, quality).unwrap_or_default();
    let far = matches!(quality, AvatarQuality::Low | AvatarQuality::VeryLow);
    let additional = if far && c.strip_additional_at_low_quality {
        Vec::new()
    } else {
        pose.additional.clone()
    };
    (payload, additional)
}

pub(super) fn quality_at(meters: f32, c: &ServerConfig) -> AvatarQuality {
    if !c.avatar_reduction || meters <= c.high_quality_distance {
        AvatarQuality::High
    } else if meters <= c.medium_quality_distance {
        AvatarQuality::Medium
    } else if meters <= c.low_quality_distance {
        AvatarQuality::Low
    } else {
        AvatarQuality::VeryLow
    }
}

/// Milliseconds between updates over this distance, as the byte sent to clients.
fn interval_at(meters: f32, c: &ServerConfig) -> u8 {
    let scale = c.reduction_base as f32 + meters * meters * c.reduction_rate;
    let interval = c.reduction_interval as f32 * scale;
    encode_avatar_interval(interval as i32, c.reduction_interval)
}

/// How long this byte stands for, in the units of [`Round::now`]. At most some seconds.
fn duration(interval: u8, c: &ServerConfig) -> u32 {
    let milliseconds = decode_avatar_interval(interval, c.reduction_interval);
    milliseconds.clamp(0, i32::from(u16::MAX) / 10) as u32 * 10
}

impl Server {
    /// A full pose from a client: `[sequence][pose][additional?]`.
    pub(super) fn handle_pose(&mut self, from: u16, payload: &[u8], additional: bool) {
        let mut r = Reader::new(payload);
        let (Ok(sequence), Ok(pose)) = (r.get_u8(), Pose::read(&mut r, additional)) else {
            return;
        };
        if let Some(movement) = self.avatars.movements.get_mut(&from) {
            movement.uplink = Some((sequence, pose.payload.clone()));
        }
        self.move_player(from, sequence, pose);
    }

    /// A delta, or a message about them: `[header][sequence][keyframe sequence][delta]`.
    pub(super) fn handle_delta(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(payload);
        let Ok(header) = r.get_u8() else {
            return Ok(());
        };
        if header & DELTA_CONTROL != 0 {
            if header == DELTA_KEYFRAME_REQUEST {
                if let Ok(sender) = r.get_u16() {
                    if let Some(movement) = self.avatars.movements.get_mut(&sender) {
                        let known = movement.deliveries.known.get(usize::from(from));
                        let measured = known.is_some_and(|known| known.measured);
                        movement.deliveries.reset(from, measured);
                        movement.due = Some(Instant::now());
                    }
                }
            }
            return Ok(());
        }
        let (Ok(sequence), Ok(keyframe)) = (r.get_u8(), r.get_u8()) else {
            return Ok(());
        };
        let Some(movement) = self.avatars.movements.get_mut(&from) else {
            return Ok(());
        };
        if header & 3 != AvatarQuality::High as u8 {
            return Ok(());
        }
        let known = movement.uplink.as_ref();
        let Some((_, before)) = known.filter(|(sequence, _)| *sequence == keyframe) else {
            let now = Instant::now();
            let recent = |at: Instant| now.duration_since(at) < NACK_INTERVAL;
            if !movement.last_nack.is_some_and(recent) {
                movement.last_nack = Some(now);
                self.send_reliable(from, DELTA_AVATAR_CHANNEL, &[DELTA_UPLINK_KEYFRAME_REQUEST]);
            }
            return Ok(());
        };
        let body = &payload[r.position()..];
        let Some((pose, length)) = delta::apply(before, body, AvatarQuality::High) else {
            return Ok(());
        };
        r.get_bytes(length)?;
        let additional = if header & 4 != 0 {
            Pose::read_additional(&mut r)?
        } else {
            Vec::new()
        };
        let pose = Pose {
            payload: pose,
            additional,
        };
        self.move_player(from, sequence, pose);
        Ok(())
    }

    fn move_player(&mut self, from: u16, sequence: u8, mut pose: Pose) {
        if self.config.additional_avatar_data_lock {
            pose.additional.clear();
        }
        let position = repack::decode_position(&pose.payload);
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        let full = self.full_quality.contains(&peer.id);
        let Some(movement) = self.avatars.movements.get_mut(&peer.id) else {
            return;
        };
        if !movement.update(sequence, pose, full, &self.config) {
            return;
        }
        peer.position = position;
        if let Some(position) = position {
            let place = |player: &mut basis_status::Player| player.position = position;
            self.status.update_player(peer.id, place);
        }
    }

    /// Sends every receiver the poses it is due for.
    pub(super) fn update_avatars(&mut self, now: Instant) {
        if now < self.avatars.next_poses {
            return;
        }
        self.avatars.next_poses = now + TICK;
        let here = self.peers.values().filter(|peer| peer.authenticated);
        let receivers: Vec<_> = here.map(|peer| (peer.id, peer.position)).collect();
        let most = receivers.iter().map(|(id, _)| usize::from(*id) + 1).max();
        let mut places = vec![None; most.unwrap_or(0)];
        for (index, (id, _)) in receivers.iter().enumerate() {
            places[usize::from(*id)] = Some(index as u32);
        }
        let since = now.duration_since(self.avatars.started);
        let round = Round {
            at: now,
            now: (since.as_micros() / 100) as u32,
            receivers,
            places,
            full_quality: &self.full_quality,
            p2p: &self.p2p,
            config: &self.config,
        };
        let peers = &self.peers;
        let movements = self.avatars.movements.iter_mut();
        let mut due: Vec<(u16, &mut Movement, Option<[f32; 3]>)> = movements
            .filter(|(_, movement)| movement.due.is_some_and(|due| due <= now))
            .filter_map(|(id, movement)| {
                let peer = peers.get(id).filter(|peer| peer.authenticated)?;
                Some((*id, movement, peer.position))
            })
            .collect();
        if due.is_empty() {
            return;
        }
        let shared = self
            .avatars
            .sharing
            .run(due.iter_mut().collect(), self.net.hurry, |due| {
                let due = due.into_iter();
                due.map(|(id, movement, origin)| movement.share(*id, *origin, &round))
                    .collect()
            });
        // From here on by receiver: who sent it, and what.
        let mut inboxes: Vec<Vec<(usize, Pending)>> = Vec::new();
        inboxes.resize_with(round.receivers.len(), Vec::new);
        for (sender, shared) in shared.into_iter().enumerate() {
            for pending in shared {
                inboxes[pending.receiver].push((sender, pending));
            }
        }
        let receivers = round.receivers.iter().map(|(id, _)| *id);
        let work = receivers
            .zip(inboxes)
            .filter(|(_, inbox)| !inbox.is_empty());
        let bundling = bundling(&self.config, self.avatars.ratio);
        let sent = self.net.serve(work.collect(), |inbox, outlet| {
            let mut text = Vec::new();
            let mut places = Vec::with_capacity(inbox.len());
            for (sender, pending) in &inbox {
                let (sender, movement, _) = &due[*sender];
                if let Some((channel, message)) = movement.message(pending.delta, pending.quality) {
                    let start = text.len();
                    text.extend_from_slice(message);
                    text[start + interval_offset(*channel, *sender)] = pending.interval;
                    places.push((*channel, start..text.len()));
                }
            }
            let messages = places.into_iter();
            let mut messages: Vec<Message<'_>> = messages
                .map(|(channel, place)| (channel, &text[place]))
                .collect();
            let bundling = bundling.as_ref().map(|bundling| Bundling {
                // An unreliable packet cannot be split.
                max_bytes: outlet.largest_packet() - BUNDLE_HEADROOM,
                ..*bundling
            });
            pack(&mut messages, bundling.as_ref(), |channel, message| {
                outlet.send_unreliable(channel, message);
            })
        });
        let mut round = Totals::default();
        for totals in sent {
            round += totals;
        }
        if round.raw_bytes > 0 {
            // Some bundles get a little larger than others.
            let ratio = round.wire_bytes as f32 / round.raw_bytes as f32 * 1.08;
            self.avatars.ratio += (ratio - self.avatars.ratio) * 0.1;
        }
        self.avatars.totals += round;
    }

    /// C# `SendAvatarMessageToClients`: another avatar, or new proportions for the current one.
    pub(super) fn handle_avatar_change(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(payload);
        let kind = r.get_u8()?;
        let mut w = Writer::new();
        w.put_u8(kind);
        w.put_u16(from);
        if kind == AVATAR_CHANGE_KIND_BODY_FIT {
            let fit = r.get_bytes(BODY_FIT_BYTES)?;
            w.put_bytes(fit);
            if let Some(peer) = self.peers.get_mut(&from) {
                let at = peer.avatar_change.len() - BODY_FIT_BYTES;
                peer.avatar_change[at..].copy_from_slice(fit);
            }
        } else {
            // Any other kind counts as a full change.
            w = Writer::new();
            w.put_u8(AVATAR_CHANGE_KIND_FULL);
            w.put_u16(from);
            if !self.allowed(from, Limit::AvatarChange) {
                return Ok(());
            }
            let (change, _) = read_avatar_change(&mut r)?;
            if let Some(refusal) = self.load_refusal(from, Content::Avatar) {
                self.send_back(from, &refusal);
                return Ok(());
            }
            w.put_bytes(&change);
            if let Some(peer) = self.peers.get_mut(&from) {
                peer.avatar_change = change;
            }
        }
        self.broadcast_except(from, AVATAR_CHANGE_CHANNEL, w.as_slice());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::net::packet;

    fn at(meters: f32) -> Vec<u8> {
        let mut payload = vec![0; 159];
        let millimetres = (meters * 1000.0) as i32;
        payload[..3].copy_from_slice(&millimetres.to_le_bytes()[..3]);
        payload
    }

    fn pose(sequence: u8, meters: f32) -> Vec<u8> {
        [&[sequence][..], &at(meters)].concat()
    }

    /// Channel and message of every pose that goes out to `to` at `now`.
    fn poses(server: &mut Server, to: u16, now: Instant) -> Vec<(u8, Vec<u8>)> {
        server.config.bundle_compression = false;
        server.avatars.next_poses = now;
        drain_outbox(server);
        server.update_avatars(now);
        drain_outbox(server)
            .into_iter()
            .filter(|(id, p)| *id == to && p[0] & 0x1F == packet::UNRELIABLE)
            .map(|(_, packet)| (packet[1], packet[2..].to_vec()))
            .collect()
    }

    /// Two players who have seen each other, at some distance from the first message.
    fn crowd() -> (Server, u16, u16) {
        let (mut server, alice, bob) = strangers();
        for movement in server.avatars.movements.values_mut() {
            for other in [2, 3] {
                movement.deliveries.reset(other, true);
            }
        }
        (server, alice, bob)
    }

    fn strangers() -> (Server, u16, u16) {
        let (mut server, admin, alice, bob) = server_with_players();
        leave(&mut server, admin);
        for id in [alice, bob] {
            let still = Pose {
                payload: at(0.0),
                additional: Vec::new(),
            };
            server.peers.get_mut(&id).unwrap().position = Some([0.0; 3]);
            server.avatars.movements.insert(id, Movement::new(still));
        }
        (server, alice, bob)
    }

    #[test]
    fn the_first_pose_is_a_keyframe_and_the_next_a_delta() {
        let (mut server, alice, bob) = crowd();
        let start = Instant::now();
        assert_eq!(
            poses(&mut server, bob, start)[0].0,
            PLAYER_AVATAR_HIGH_CHANNEL
        );
        assert!(poses(&mut server, bob, start + TICK).is_empty());
        server.handle_pose(alice, &pose(1, 1.0), false);
        let early = start + Duration::from_millis(20);
        assert!(poses(&mut server, bob, early).is_empty(), "50 ms apart");
        let sent = poses(&mut server, bob, start + Duration::from_millis(60));
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, DELTA_AVATAR_CHANNEL);
        // [header][player][interval][sequence][keyframe sequence][delta]
        assert_eq!(sent[0].1[..5], [3, 2, 0, 1, 0]);
        let rebuilt = delta::apply(&at(0.0), &sent[0].1[5..], AvatarQuality::High);
        assert_eq!(rebuilt.unwrap().0, at(1.0));
    }

    #[test]
    fn strangers_first_see_the_smallest_version_even_of_a_player_standing_still() {
        let (mut server, _, bob) = strangers();
        let start = Instant::now();
        let first = poses(&mut server, bob, start);
        assert_eq!(first[0].0, PLAYER_AVATAR_VERY_LOW_CHANNEL);
        let movement = server.avatars.movements.get_mut(&2).unwrap();
        movement.forget(3);
        movement.show_to_newcomer(3);
        let again = poses(&mut server, bob, start + TICK);
        assert_eq!(again[0].0, PLAYER_AVATAR_VERY_LOW_CHANNEL);
    }

    #[test]
    fn distance_lowers_quality_and_rate() {
        let (mut server, alice, bob) = crowd();
        let start = Instant::now();
        poses(&mut server, bob, start);
        server.handle_pose(alice, &pose(1, 30.0), false);
        // 50 * (1 + 30 * 30 * 0.005) = 275 ms.
        let before = start + Duration::from_millis(270);
        assert!(poses(&mut server, bob, before).is_empty());
        let sent = poses(&mut server, bob, start + Duration::from_millis(280));
        assert_eq!(sent[0].0, PLAYER_AVATAR_LOW_CHANNEL);
        let interval = encode_avatar_interval(275, 50);
        assert_eq!(
            sent[0].1[..3],
            [2, interval, 0],
            "the last keyframe comes first"
        );
        let later = start + Duration::from_millis(600);
        assert_eq!(poses(&mut server, bob, later)[0].0, DELTA_AVATAR_CHANNEL);
        server.full_quality.insert(2);
        server.handle_pose(alice, &pose(2, 30.0), false);
        let sent = poses(&mut server, bob, later + TICK);
        assert_eq!(sent[0].0, PLAYER_AVATAR_HIGH_CHANNEL);
    }

    #[test]
    fn deltas_of_clients_are_applied_and_unknown_keyframes_asked_for() {
        let (mut server, alice, bob) = crowd();
        server.handle_pose(alice, &pose(1, 1.0), false);
        let change = delta::build(&at(1.0), &at(2.0), AvatarQuality::High).unwrap();
        server
            .handle_delta(alice, &[&[3, 2, 1][..], &change].concat())
            .unwrap();
        assert_eq!(server.peers[&alice].position, Some([2.0, 0.0, 0.0]));
        drain_outbox(&server);
        for _ in 0..2 {
            let unknown = [&[3, 3, 77][..], &change].concat();
            server.handle_delta(alice, &unknown).unwrap();
        }
        let asked = sent_on(&server, alice, DELTA_AVATAR_CHANNEL);
        assert_eq!(asked, [[DELTA_UPLINK_KEYFRAME_REQUEST]], "once a second");

        let start = Instant::now();
        poses(&mut server, bob, start);
        let request = [DELTA_KEYFRAME_REQUEST, 2, 0];
        server.handle_delta(bob, &request).unwrap();
        let again = poses(&mut server, bob, start + TICK);
        assert_eq!(again[0].0, PLAYER_AVATAR_HIGH_CHANNEL);
    }

    #[test]
    fn stale_poses_are_ignored() {
        let (mut server, alice, _) = crowd();
        server.handle_pose(alice, &pose(5, 5.0), false);
        for old in [5, 4, 5u8.wrapping_sub(100)] {
            server.handle_pose(alice, &pose(old, 1.0), false);
        }
        assert_eq!(server.peers[&alice].position, Some([5.0, 0.0, 0.0]));
    }

    #[test]
    fn attached_data_follows_the_settings() {
        let (mut server, alice, bob) = crowd();
        let start = Instant::now();
        poses(&mut server, bob, start);
        let extra = [1, 0, 2, 1, 0xAA, 0xBB];
        let mut seen = |sequence: u8, meters: f32, delay: u64| {
            let message = [&pose(sequence, meters)[..], &extra].concat();
            server.handle_pose(alice, &message, true);
            // Far enough apart for a new keyframe.
            server.avatars.movements.get_mut(&2).unwrap().keyframe_at -= Duration::from_secs(3);
            let message = [&pose(sequence + 1, meters)[..], &extra].concat();
            server.handle_pose(alice, &message, true);
            let now = start + Duration::from_secs(delay);
            poses(&mut server, bob, now)[0].1.ends_with(&extra)
        };
        assert!(seen(1, 1.0, 1));
        assert!(!seen(3, 30.0, 2));
        assert!(seen(5, 15.0, 3));
        server.config.additional_avatar_data_lock = true;
        let message = [&pose(9, 1.0)[..], &extra].concat();
        server.handle_pose(alice, &message, true);
        assert!(server.avatars.movements[&2].pose.additional.is_empty());
    }

    #[test]
    fn proportions_change_without_the_avatar() {
        let (mut server, alice, bob) = crowd();
        // [kind][load mode][length][avatar][index][arm][leg][torso]
        let change = [0, 1, 2, 0, b'a', b'b', 3, 1, 0, 2, 0, 3, 0];
        server.handle_avatar_change(alice, &change).unwrap();
        let expected = [&[0, 2, 0][..], &change[1..]].concat();
        assert_eq!(sent_on(&server, bob, AVATAR_CHANGE_CHANNEL), [expected]);
        let fit = [1, 9, 0, 8, 0, 7, 0];
        server.handle_avatar_change(alice, &fit).unwrap();
        let expected = [&[1, 2, 0][..], &fit[1..]].concat();
        assert_eq!(sent_on(&server, bob, AVATAR_CHANGE_CHANNEL), [expected]);
        let stored = &server.peers[&alice].avatar_change;
        assert_eq!(*stored, [&change[1..7], &fit[1..]].concat());
        assert!(server.handle_avatar_change(alice, &change[..8]).is_err());
        server.config.avatars_locked = true;
        server.handle_avatar_change(alice, &change).unwrap();
        assert!(sent_on(&server, bob, AVATAR_CHANGE_CHANNEL).is_empty());
    }
}
