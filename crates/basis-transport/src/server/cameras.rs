//! Picture-in-picture cameras and their pucks: ports of C# `BasisNetworkPIPCamera` and
//! `BasisNetworkHandleCameraPuckShare`.

use super::*;

const PUCK_SHARED: u8 = 0;
const PUCK_MOVE: u8 = 1;
const PUCK_RELEASE: u8 = 2;
/// Position and rotation: seven floats, relayed unread.
const POSE_BYTES: usize = 28;

#[derive(Default)]
pub(super) struct Camera {
    pose: Vec<u8>,
    /// When the pose last changed; `None` while the camera does not exist.
    changed: Option<Instant>,
    puck_shared: bool,
    sent: HashMap<u16, Instant>,
}

fn camera_state(owner: u16, pose: Option<&[u8]>) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u16(owner);
    w.put_bool(pose.is_some());
    w.put_bytes(pose.unwrap_or_default());
    w.into_vec()
}

fn puck_event(op: u8, player: u16, body: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u8(events::CAMERA_PUCK);
    w.put_u8(op);
    w.put_u16(player);
    w.put_bytes(body);
    w.into_vec()
}

impl Server {
    pub(super) fn handle_camera_state(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let owner = from;
        let mut r = Reader::new(payload);
        let pose = if r.get_bool()? {
            Some(r.get_bytes(POSE_BYTES)?)
        } else {
            None
        };
        if let Some(pose) = pose {
            let camera = self.cameras.entry(owner).or_default();
            camera.pose = pose.to_vec();
            camera.changed = Some(Instant::now());
        } else if let Some(camera) = self.cameras.get_mut(&owner) {
            *camera = Camera::default();
        }
        self.broadcast_except(from, CAMERA_STATE_CHANNEL, &camera_state(owner, pose));
        Ok(())
    }

    pub(super) fn handle_camera_position(
        &mut self,
        from: u16,
        payload: &[u8],
    ) -> Result<(), String> {
        let pose = Reader::new(payload).get_bytes(POSE_BYTES)?;
        let camera = self.cameras.get_mut(&from);
        if let Some(camera) = camera.filter(|camera| camera.changed.is_some()) {
            camera.pose = pose.to_vec();
            camera.changed = Some(Instant::now());
        }
        Ok(())
    }

    /// Sends camera poses that changed, less often the further a player is from the owner.
    pub(super) fn update_cameras(&mut self, now: Instant) {
        if self.cameras.is_empty() {
            return;
        }
        let players: Vec<(u16, [f32; 3], bool)> = self
            .peers
            .values()
            .filter(|peer| peer.authenticated)
            .filter_map(|peer| {
                let direct = peer.capabilities & capability::DIRECT_CAMERA != 0;
                Some((peer.id, peer.position?, direct))
            })
            .collect();
        let base = self.config.reduction_interval;
        let multiplier = self.config.reduction_base as f32;
        let rate = self.config.reduction_rate;
        let mut outgoing = Vec::new();
        for (&owner, camera) in &mut self.cameras {
            let Some(changed) = camera.changed else {
                continue;
            };
            let Some((_, origin, owner_direct)) = players.iter().find(|p| p.0 == owner) else {
                continue;
            };
            let message = [&owner.to_le_bytes()[..], &camera.pose].concat();
            for (id, position, direct) in &players {
                if *id == owner || (*owner_direct && *direct && self.p2p.is_offloaded(owner, *id)) {
                    continue;
                }
                if let Some(last) = camera.sent.get(id) {
                    let meters = distance(*origin, *position);
                    let raw = base as f32 * (multiplier + meters * meters * rate);
                    let interval = base + (raw as i32 - base).clamp(0, 255);
                    if *last >= changed
                        || now.duration_since(*last) < Duration::from_millis(interval.max(0) as u64)
                    {
                        continue;
                    }
                }
                camera.sent.insert(*id, now);
                outgoing.push((*id, message.clone()));
            }
        }
        for (to, message) in outgoing {
            self.net
                .send(to, CAMERA_POSITION_CHANNEL, &message, SEQUENCED);
        }
    }

    pub(super) fn handle_puck_share(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let [_, op, body @ ..] = payload else {
            return Ok(());
        };
        let sender = from;
        if *op == PUCK_SHARED {
            let Some(shared) = body.first().map(|value| *value != 0) else {
                return Ok(());
            };
            if !self.allowed(from, Limit::PuckState) {
                return Ok(());
            }
            let camera = self.cameras.entry(sender).or_default();
            if camera.puck_shared != shared {
                camera.puck_shared = shared;
                let event = puck_event(PUCK_SHARED, sender, &[u8::from(shared)]);
                self.broadcast_except(from, EVENTS_CHANNEL, &event);
            }
            return Ok(());
        }
        let (limit, body_length) = match *op {
            PUCK_MOVE => (Limit::PuckMove, 2 + POSE_BYTES),
            PUCK_RELEASE => (Limit::PuckState, 2),
            _ => return Ok(()),
        };
        let Some(body) = body.get(..body_length) else {
            return Ok(());
        };
        let owner = u16::from_le_bytes([body[0], body[1]]);
        if !self.allowed(from, limit) || owner == sender {
            return Ok(());
        }
        // A grab may still be let go after the owner stopped sharing.
        let reachable = self.cameras.get(&owner).is_some_and(|camera| {
            camera.changed.is_some() && (camera.puck_shared || *op == PUCK_RELEASE)
        });
        if reachable {
            let delivery = if *op == PUCK_MOVE {
                SEQUENCED
            } else {
                RELIABLE_ORDERED
            };
            let event = puck_event(*op, sender, &body[2..]);
            for to in self.relay_targets(from, &[owner]) {
                self.net.send(to, EVENTS_CHANNEL, &event, delivery);
            }
        }
        Ok(())
    }

    /// Cameras for a player who just joined.
    pub(super) fn send_cameras(&mut self, to: u16) {
        let mut messages = Vec::new();
        for (owner, camera) in self.cameras.iter().filter(|(_, c)| c.changed.is_some()) {
            let state = camera_state(*owner, Some(&camera.pose));
            messages.push((CAMERA_STATE_CHANNEL, state));
            if camera.puck_shared {
                messages.push((EVENTS_CHANNEL, puck_event(PUCK_SHARED, *owner, &[1])));
            }
        }
        for (channel, message) in messages {
            self.send_reliable(to, channel, &message);
        }
    }

    /// The camera of a player already removed from `peers`.
    pub(super) fn leave_cameras(&mut self, player: u16) {
        if let Some(camera) = self.cameras.remove(&player) {
            if camera.changed.is_some() {
                self.broadcast_reliable_all(CAMERA_STATE_CHANNEL, &camera_state(player, None));
            }
        }
        for camera in self.cameras.values_mut() {
            camera.sent.remove(&player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::net::packet::CHANNELED_HEADER;

    const POSE: [u8; POSE_BYTES] = [7; POSE_BYTES];

    #[test]
    fn cameras_are_announced_replayed_and_removed() {
        let (mut server, _, alice, bob) = server_with_players();
        let state = [&[1][..], &POSE].concat();
        send(&mut server, alice, CAMERA_STATE_CHANNEL, &state[..20]);
        assert!(drain_outbox(&server).is_empty());
        send(&mut server, alice, CAMERA_STATE_CHANNEL, &state);
        let announced = [&[2, 0, 1][..], &POSE].concat();
        let expected = [(RELIABLE_ORDERED, announced)];
        assert_eq!(received(&server, bob, CAMERA_STATE_CHANNEL), expected);
        send(&mut server, alice, EVENTS_CHANNEL, &[11, PUCK_SHARED, 1]);
        drain_outbox(&server);
        server.send_cameras(bob);
        let replay = drain_outbox(&server);
        assert_eq!(replay.len(), 2);
        assert_eq!(replay[0].1[CHANNELED_HEADER..], expected[0].1);
        assert_eq!(replay[1].1[CHANNELED_HEADER..], [11, PUCK_SHARED, 2, 0, 1]);
        leave(&mut server, alice);
        let gone = [(RELIABLE_ORDERED, vec![2, 0, 0])];
        assert_eq!(received(&server, bob, CAMERA_STATE_CHANNEL), gone);
    }

    #[test]
    fn camera_poses_are_sent_once_and_less_often_from_afar() {
        let (mut server, admin, alice, bob) = server_with_players();
        for (id, x) in [(admin, 0.0), (alice, 0.0), (bob, 25.0)] {
            server.peers.get_mut(&id).unwrap().position = Some([x, 0.0, 0.0]);
        }
        send(&mut server, alice, CAMERA_POSITION_CHANNEL, &POSE);
        assert!(server.cameras.is_empty(), "no camera to move");
        let state = [&[1][..], &POSE].concat();
        send(&mut server, alice, CAMERA_STATE_CHANNEL, &state);
        drain_outbox(&server);
        let start = Instant::now();
        let sent_at = |server: &mut Server, milliseconds: u64| {
            server.update_cameras(start + Duration::from_millis(milliseconds));
            let sent = drain_outbox(server);
            assert!(sent
                .iter()
                .all(|(_, p)| p[3] == CAMERA_POSITION_CHANNEL * 4 + SEQUENCED));
            [admin, bob].map(|to| sent.iter().filter(|(id, _)| *id == to).count())
        };
        assert_eq!(sent_at(&mut server, 0), [1, 1]);
        assert_eq!(sent_at(&mut server, 1000), [0, 0], "nothing moved");
        // 50 ms next to the owner, 50 * (1 + 25 * 25 * 0.005) = 206 ms at 25 m.
        let camera = server.cameras.get_mut(&2).unwrap();
        camera.sent.values_mut().for_each(|at| *at = start);
        camera.changed = Some(start + Duration::from_millis(1));
        assert_eq!(sent_at(&mut server, 49), [0, 0]);
        assert_eq!(sent_at(&mut server, 50), [1, 0]);
        assert_eq!(sent_at(&mut server, 205), [0, 0]);
        assert_eq!(sent_at(&mut server, 206), [0, 1]);
    }

    #[test]
    fn pucks_move_only_while_shared() {
        let (mut server, _, alice, bob) = server_with_players();
        let state = [&[1][..], &POSE].concat();
        send(&mut server, alice, CAMERA_STATE_CHANNEL, &state);
        let grab = [&[11, PUCK_MOVE, 2, 0][..], &POSE].concat();
        send(&mut server, bob, EVENTS_CHANNEL, &grab);
        assert!(received(&server, alice, EVENTS_CHANNEL).is_empty());
        send(&mut server, alice, EVENTS_CHANNEL, &[11, PUCK_SHARED, 1]);
        send(&mut server, bob, EVENTS_CHANNEL, &grab);
        let moved = [&[11, PUCK_MOVE, 3, 0][..], &POSE].concat();
        assert_eq!(
            received(&server, alice, EVENTS_CHANNEL),
            [(SEQUENCED, moved)]
        );
        send(&mut server, alice, EVENTS_CHANNEL, &[11, PUCK_SHARED, 0]);
        send(&mut server, bob, EVENTS_CHANNEL, &[11, PUCK_RELEASE, 2, 0]);
        let released = [(RELIABLE_ORDERED, vec![11, PUCK_RELEASE, 3, 0])];
        assert_eq!(received(&server, alice, EVENTS_CHANNEL), released);
    }
}
