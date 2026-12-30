//! Scene and avatar data, picture-in-picture cameras, shared content and static objects:
//! ports of C# `BasisNetworkingGeneric`, `BasisNetworkPIPCamera`,
//! `BasisNetworkHandleCameraPuckShare`, `BasisNetworkContentShare` and
//! `BasisNetworkResourceManagement.SetStatic`.

use super::*;
use basis_protocol::share::*;

/// LiteNetLib `DeliveryMethod` values.
pub(super) const RELIABLE_UNORDERED: u8 = 0;
pub(super) const SEQUENCED: u8 = 1;
pub(super) const RELIABLE_ORDERED: u8 = 2;
pub(super) const UNRELIABLE: u8 = 4;

const IMAGE_SHARE_ID: &str = "BasisImagePickupManager";
const CLIP_SHARE_ID: &str = "BasisMediaClipShare";
/// First bytes of image messages that carry an animation.
const ANIMATIONS: [u8; 2] = [6, 7];
const EVENT_PUCK_SHARE: u8 = 11;
const PUCK_SHARED: u8 = 0;
const PUCK_MOVE: u8 = 1;
const PUCK_RELEASE: u8 = 2;
/// Position and rotation: seven floats, relayed unread.
const POSE_BYTES: usize = 28;
const CAPABILITY_DIRECT_CAMERA: u8 = 4;

/// Bytes a sender may have fanned out: two seconds' worth of the allowed rate. One wide relay may
/// overdraw it: requiring the whole charge to fit would stop that sender forever.
#[derive(Default)]
pub(super) struct Egress {
    state: Option<(f64, Instant)>,
}

impl Egress {
    /// `megabits` per second; zero or less means no limit.
    fn try_spend(&mut self, megabits: f64, bytes: usize, now: Instant) -> bool {
        if megabits <= 0.0 || bytes == 0 {
            return true;
        }
        let rate = megabits * 125_000.0;
        let burst = rate * 2.0;
        let (tokens, last) = self.state.unwrap_or((burst, now));
        let elapsed = now.duration_since(last).as_secs_f64();
        let tokens = (tokens + elapsed * rate).min(burst);
        let allowed = tokens > 0.0;
        self.state = Some((
            if allowed {
                tokens - bytes as f64
            } else {
                tokens
            },
            now,
        ));
        allowed
    }
}

#[derive(Default)]
pub(super) struct Camera {
    pose: Vec<u8>,
    /// When the pose last changed; `None` while the camera does not exist.
    changed: Option<Instant>,
    puck_shared: bool,
    sent: HashMap<u16, Instant>,
}

pub(super) struct Sphere {
    message: Vec<u8>,
    sharer: u16,
    protected: bool,
    dropped: Instant,
    /// When its sharer left. Their id may be reused, so it no longer identifies them.
    left: Option<Instant>,
    /// Lifetime in seconds if it is a portal, 0 meaning persistent.
    portal: Option<u32>,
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
    w.put_u8(EVENT_PUCK_SHARE);
    w.put_u8(op);
    w.put_u16(player);
    w.put_bytes(body);
    w.into_vec()
}

impl Server {
    /// Everyone but the sender, or exactly the listed players.
    fn relay_targets(&self, from: SocketAddr, recipients: &[u16]) -> Vec<SocketAddr> {
        self.players()
            .into_iter()
            .filter(|(id, addr)| match recipients {
                [] => *addr != from,
                listed => listed.contains(id),
            })
            .map(|(_, addr)| addr)
            .collect()
    }

    fn fan_out(&self, recipients: &[u16]) -> usize {
        match recipients.len() {
            0 => self.peers.values().filter(|p| p.authenticated).count() - 1,
            listed => listed,
        }
        .max(1)
    }

    pub(super) fn relay_scene(
        &mut self,
        from: SocketAddr,
        channel: u8,
        scene: &SceneData,
        delivery: u8,
    ) {
        let index = Some(scene.message_index);
        let is_image = self.net_ids.get(IMAGE_SHARE_ID).copied() == index;
        let is_clip = self.net_ids.get(CLIP_SHARE_ID).copied() == index;
        let c = &self.config;
        let kind = scene.payload.first();
        // Offers and chunks of a clip.
        let locked_clip = is_clip && c.video_clips_locked && matches!(kind, Some(1 | 2));
        let animation = kind.is_some_and(|kind| ANIMATIONS.contains(kind));
        let locked_gif = is_image && c.gifs_locked && animation;
        if (locked_clip || locked_gif) && !self.may(from, admin::GLOBAL_LOCK) {
            return;
        }
        let bytes = scene.payload.len() * self.fan_out(&scene.recipients);
        let enforced = f64::from(c.image_enforcement_percent.max(100)) / 100.0;
        let image_megabits = f64::from(c.image_egress_mbps) * enforced;
        let megabits = f64::from(c.max_scene_relay_mbps);
        let too_large = self.is_too_large(&scene.payload);
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        let now = Instant::now();
        let allowed = if is_image {
            peer.image_egress.try_spend(image_megabits, bytes, now)
        } else {
            !too_large && peer.scene_egress.try_spend(megabits, bytes, now)
        };
        if !allowed {
            return;
        }
        let relay = build_server_scene_data(peer.id, scene);
        for to in self.relay_targets(from, &scene.recipients) {
            // A clip message naming its own sender is meant for the server's cache.
            if !(is_clip && to == from) {
                self.send_as(to, channel, &relay, delivery);
            }
        }
    }

    fn is_too_large(&self, payload: &[u8]) -> bool {
        let most = self.config.max_relay_payload_bytes;
        most > 0 && payload.len() > most as usize
    }

    pub(super) fn relay_avatar_data(
        &mut self,
        from: SocketAddr,
        channel: u8,
        avatar: &AvatarData,
        delivery: u8,
    ) {
        let bytes = avatar.payload.len() * self.fan_out(&avatar.recipients);
        let megabits = f64::from(self.config.max_avatar_relay_mbps);
        if self.is_too_large(&avatar.payload) {
            return;
        }
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        let egress = &mut peer.avatar_egress;
        if !egress.try_spend(megabits, bytes, Instant::now()) {
            return;
        }
        let relay = build_server_avatar_data(peer.id, avatar);
        for to in self.relay_targets(from, &avatar.recipients) {
            self.send_as(to, channel, &relay, delivery);
        }
    }

    pub(super) fn handle_camera_state(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let owner = self.peers[&from].id;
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
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let pose = Reader::new(payload).get_bytes(POSE_BYTES)?;
        let camera = self.cameras.get_mut(&self.peers[&from].id);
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
        let players: Vec<(u16, SocketAddr, [f32; 3], bool)> = self
            .peers
            .values()
            .filter(|peer| peer.authenticated)
            .filter_map(|peer| {
                let direct = peer.capabilities & CAPABILITY_DIRECT_CAMERA != 0;
                Some((peer.id, peer.endpoint, peer.position?, direct))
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
            let Some((_, _, origin, owner_direct)) = players.iter().find(|p| p.0 == owner) else {
                continue;
            };
            let message = [&owner.to_le_bytes()[..], &camera.pose].concat();
            for (id, addr, position, direct) in &players {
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
                outgoing.push((*addr, message.clone()));
            }
        }
        for (to, message) in outgoing {
            self.send_as(to, CAMERA_POSITION_CHANNEL, &message, SEQUENCED);
        }
    }

    pub(super) fn handle_puck_share(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let [_, op, body @ ..] = payload else {
            return Ok(());
        };
        let sender = self.peers[&from].id;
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
                self.send_as(to, EVENTS_CHANNEL, &event, delivery);
            }
        }
        Ok(())
    }

    /// Cameras and shared content for a player who just joined.
    pub(super) fn send_relay_state(&mut self, to: SocketAddr) {
        let mut messages = Vec::new();
        for (owner, camera) in self.cameras.iter().filter(|(_, c)| c.changed.is_some()) {
            let state = camera_state(*owner, Some(&camera.pose));
            messages.push((CAMERA_STATE_CHANNEL, state));
            if camera.puck_shared {
                messages.push((EVENTS_CHANNEL, puck_event(PUCK_SHARED, *owner, &[1])));
            }
        }
        for sphere in self.spheres.values() {
            messages.push((CONTENT_SHARE_CHANNEL, sphere.message.clone()));
        }
        for (channel, message) in messages {
            self.send_as(to, channel, &message, RELIABLE_ORDERED);
        }
    }

    pub(super) fn handle_content_share(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let mut r = Reader::new(payload);
        match r.get_u8() {
            Ok(SHARE_SUB_CLEANUP) => {
                let id = r.get_string()?;
                self.handle_share_cleanup(from, &id);
            }
            Ok(_) => {
                let share = ContentShare::parse(&mut r)?;
                self.handle_share_drop(from, &share);
            }
            Err(_) => {}
        }
        Ok(())
    }

    /// Name of the item type if an admin has locked it for this player.
    fn locked_item(&self, from: SocketAddr, kind: u8) -> Option<&'static str> {
        let (locked, node, name) = match kind {
            SHARE_AVATAR => (
                self.config.avatars_locked,
                basis_permissions::NODE_RESOURCE_LOCK_BYPASS_AVATAR,
                "Avatar",
            ),
            SHARE_PROP => (
                self.config.props_locked,
                basis_permissions::NODE_RESOURCE_LOCK_BYPASS_PROP,
                "Prop",
            ),
            SHARE_WORLD => (
                self.config.worlds_locked,
                basis_permissions::NODE_RESOURCE_LOCK_BYPASS_WORLD,
                "World",
            ),
            SHARE_SERVER => (
                self.config.servers_locked,
                basis_permissions::NODE_RESOURCE_LOCK_BYPASS_SERVER,
                "Server share",
            ),
            _ => return None,
        };
        (locked && !self.may(from, node)).then_some(name)
    }

    fn handle_share_drop(&mut self, from: SocketAddr, share: &ContentShare) {
        if !self.may(from, "basis.contentshare.create") {
            return;
        }
        let refused = |why: &str| {
            error!("Content share from {from} refused: {why}.");
        };
        let id_length = text_length(&share.sphere_id);
        if id_length == 0
            || id_length > MAX_SPHERE_ID_LENGTH
            || text_length(&share.password) > MAX_PASSWORD_LENGTH
        {
            return refused("sphere id or password length");
        }
        if share.kind > SHARE_CAMERA_PRESET {
            return refused("unknown type");
        }
        let mut portal = None;
        if share.kind == SHARE_PORTAL {
            if !self.may(from, "basis.contentshare.portal") {
                {
                    self.send_back(from, "You do not have permission to drop portals.");
                    return;
                }
            }
            portal = portal_lifetime(&share.password);
            if portal.is_none()
                || share.url.trim().is_empty()
                || text_length(&share.url) > MAX_TEXT_LENGTH
            {
                return refused("portal destination or lifetime");
            }
        }
        if text_length(&share.url) > max_share_length(share.kind) {
            return refused("payload length");
        }
        let mut kinds = vec![share.kind];
        let readable = match share.kind {
            SHARE_LINK => is_plain_link(&share.url),
            SHARE_TEXT => !share.url.trim().is_empty(),
            SHARE_SETTING => is_setting(&share.url),
            SHARE_FOLDER => match folder_item_kinds(&share.url) {
                Some(items) => {
                    kinds = items;
                    true
                }
                None => false,
            },
            _ => true,
        };
        if !readable {
            return refused("unreadable payload");
        }
        if let Some(name) = kinds.iter().find_map(|kind| self.locked_item(from, *kind)) {
            let message = format!("{name} loading is currently disabled by an admin.");
            {
                self.send_back(from, &message);
                return;
            }
        }
        let protected = self.may(from, "basis.protection");
        let peer = &self.peers[&from];
        let active = |s: &&Sphere| s.left.is_none() && s.sharer == peer.id;
        if self.spheres.values().filter(active).count() >= self.config.max_spheres.max(0) as usize {
            return refused("sphere limit reached");
        }
        if self.spheres.contains_key(&share.sphere_id) {
            return refused("sphere already exists");
        }
        let sphere = Sphere {
            message: share.build(peer.id, &peer.did, &peer.metadata.display_name, protected),
            sharer: peer.id,
            protected,
            dropped: Instant::now(),
            left: None,
            portal,
        };
        info!(
            "Content sphere dropped: {} type={}",
            share.sphere_id, share.kind
        );
        self.broadcast_reliable_all(CONTENT_SHARE_CHANNEL, &sphere.message);
        self.spheres.insert(share.sphere_id.clone(), sphere);
    }

    fn handle_share_cleanup(&mut self, from: SocketAddr, id: &str) {
        let requester = self.peers[&from].id;
        let Some(sphere) = self.spheres.get(id) else {
            // Only the requester still shows it.
            let cleanup = build_share_cleanup(requester, id);
            {
                self.send_reliable(from, CONTENT_SHARE_CHANNEL, &cleanup);
                return;
            }
        };
        if !self.may(from, "basis.contentshare.delete") {
            {
                self.send_back(from, "You do not have permission to remove shared content.");
                return;
            }
        }
        let is_sharer = sphere.left.is_none() && sphere.sharer == requester;
        if !is_sharer && !self.may(from, "basis.protection") {
            if sphere.protected {
                {
                    self.send_back(
                    from,
                    "This was shared by a protected player, so only they or a moderator can remove it.",
                );
                    return;
                }
            }
            if self.config.content_removal_locked {
                {
                    self.send_back(
                    from,
                    "An admin has locked removing other players' content, so only the player who shared this can remove it.",
                );
                    return;
                }
            }
        }
        self.remove_sphere(id, requester);
    }

    fn remove_sphere(&mut self, id: &str, player: u16) {
        self.spheres.remove(id);
        info!("Content sphere removed: {id}");
        self.broadcast_reliable_all(CONTENT_SHARE_CHANNEL, &build_share_cleanup(player, id));
    }

    pub(super) fn expire_spheres(&mut self, now: Instant) {
        let seconds = |value: i32| Duration::from_secs(value.max(0) as u64);
        let leave = seconds(self.config.sphere_leave_timeout);
        let deletion = seconds(self.config.sphere_deletion_timer);
        let due: Vec<(String, u16)> = self
            .spheres
            .iter()
            .filter(|(_, sphere)| {
                let age = now.duration_since(sphere.dropped);
                match sphere.portal {
                    Some(0) => false,
                    Some(lifetime) => age >= Duration::from_secs(u64::from(lifetime)),
                    None => {
                        sphere
                            .left
                            .is_some_and(|at| now.duration_since(at) >= leave)
                            || (!deletion.is_zero() && age >= deletion)
                    }
                }
            })
            .map(|(id, sphere)| (id.clone(), sphere.sharer))
            .collect();
        for (id, sharer) in due {
            self.remove_sphere(&id, sharer);
        }
    }

    /// Camera and shared content of a player already removed from `peers`.
    pub(super) fn release_player_relays(&mut self, player: u16) {
        if let Some(camera) = self.cameras.remove(&player) {
            if camera.changed.is_some() {
                self.broadcast_reliable_all(CAMERA_STATE_CHANNEL, &camera_state(player, None));
            }
        }
        for camera in self.cameras.values_mut() {
            camera.sent.remove(&player);
        }
        let keep = self.config.sphere_leave_timeout > 0;
        let mut gone = Vec::new();
        for (id, sphere) in &mut self.spheres {
            if sphere.left.is_none() && sphere.sharer == player {
                if keep || sphere.portal == Some(0) {
                    sphere.left = Some(Instant::now());
                } else {
                    gone.push(id.clone());
                }
            }
        }
        for id in gone {
            self.remove_sphere(&id, player);
        }
    }

    /// Nobody is connected any more: only persistent portals stay.
    pub(super) fn reset_spheres(&mut self) {
        self.spheres.retain(|_, sphere| sphere.portal == Some(0));
    }

    pub(super) fn handle_modify_resource(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let mut request = ModifyResource::parse(payload)?;
        if matches!(request.op, MODIFY_SAVE_TO_DISK | MODIFY_REMOVE_FROM_DISK) {
            let node = "basis.resource.savetodisk";
            let reply = if self.may(from, node) {
                "This server does not write files, so content cannot be saved to it.".to_string()
            } else {
                format!("No permission: {node}")
            };
            self.send_back(from, &reply);
            return Ok(());
        }
        let moderator = self.may(from, admin::PROTECTION);
        let peer = &self.peers[&from];
        let own = |creator: &str| peer.verified && !peer.did.is_empty() && peer.did == creator;
        let Some(stored) = self.resources.get_mut(&request.id) else {
            return Ok(());
        };
        let current = parse_resource_summary(stored)?;
        // Admin-locked implies frozen, and only a moderator may enter or leave that state.
        let admin = request.static_admin;
        let frozen = request.is_static || admin;
        let allowed = moderator || own(&current.creator) && !admin && !current.static_admin;
        let unchanged = (current.is_static, current.static_admin) == (frozen, admin);
        if request.op != MODIFY_STATIC || !allowed || unchanged {
            return Ok(());
        }
        set_resource_static(stored, frozen, admin)?;
        request.is_static = frozen;
        request.mode = current.mode;
        self.broadcast_reliable_all(MODIFY_RESOURCE_CHANNEL, &request.build());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    const POSE: [u8; POSE_BYTES] = [7; POSE_BYTES];

    /// `(delivery, payload)` of the messages sent to `to` on `channel`.
    fn received(server: &Server, to: SocketAddr, channel: u8) -> Vec<(u8, Vec<u8>)> {
        drain_outbox(server)
            .into_iter()
            .filter(|(addr, _)| *addr == to)
            .filter_map(|(_, p)| match p[0] & 0x1F {
                PROP_UNRELIABLE if p[1] == channel => Some((UNRELIABLE, p[2..].to_vec())),
                PROP_CHANNELED if p[3] / 4 == channel => {
                    Some((p[3] % 4, p[CHANNELED_HEADER..].to_vec()))
                }
                _ => None,
            })
            .collect()
    }

    fn send(server: &mut Server, from: SocketAddr, channel: u8, payload: &[u8]) {
        server.dispatch_app(from, channel, payload, RELIABLE_ORDERED);
    }

    fn share(id: &str, kind: u8, url: &str, password: &str) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(SHARE_SUB_DROP);
        for text in [id, url, password] {
            w.put_string(text);
        }
        w.put_u8(kind);
        w.put_bytes(&[0; 12]);
        w.into_vec()
    }

    fn cleanup(id: &str) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(SHARE_SUB_CLEANUP);
        w.put_string(id);
        w.into_vec()
    }

    fn drop_sphere(server: &mut Server, from: SocketAddr, id: &str) {
        let message = share(id, SHARE_PROP, "https://e.io/a", "pw");
        send(server, from, CONTENT_SHARE_CHANNEL, &message);
        assert!(server.spheres.contains_key(id));
    }

    #[test]
    fn scene_and_avatar_data_keep_channel_delivery_and_recipients() {
        let (mut server, _, alice, bob) = server_with_players();
        let to_bob = [9, 0, 1, 0, 3, 0, 42];
        let to_all = [9, 0, 0, 0, 42];
        for channel in [SCENE_CHANNEL, DIRECT_SCENE_CHANNEL] {
            for delivery in [
                RELIABLE_UNORDERED,
                SEQUENCED,
                RELIABLE_ORDERED,
                3,
                UNRELIABLE,
            ] {
                for message in [&to_bob[..], &to_all] {
                    server.dispatch_app(alice, channel, message, delivery);
                    let expected = [(delivery, vec![2, 0, 9, 0, 42])];
                    assert_eq!(received(&server, bob, channel), expected);
                }
            }
        }
        // [player][link][index][recipients: 1 and 2][payload]
        let avatar = [5, 0, 1, 2, 2, 0, 1, 0, 1, 0, 42];
        server.dispatch_app(alice, DIRECT_AVATAR_CHANNEL, &avatar, UNRELIABLE);
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 1, "a recipient listed twice gets it once");
        assert_eq!(
            sent[0].1[1..],
            [DIRECT_AVATAR_CHANNEL, 2, 0, 5, 0, 1, 2, 42]
        );
    }

    #[test]
    fn relays_are_limited_in_size_and_rate_but_images_are_not() {
        let (mut server, _, alice, bob) = server_with_players();
        let message = |size: usize| [&[9, 0, 0, 0][..], &vec![0; size]].concat();
        send(&mut server, alice, SCENE_CHANNEL, &message(1024 * 1024 + 1));
        assert!(drain_outbox(&server).is_empty());
        let mut relayed = 0;
        for _ in 0..40 {
            server.peers.get_mut(&bob).unwrap().senders.clear();
            send(&mut server, alice, SCENE_CHANNEL, &message(1_000_000));
            relayed += usize::from(!drain_outbox(&server).is_empty());
        }
        assert!((8..12).contains(&relayed), "{relayed} of 40 relayed");
        server.net_ids.insert(IMAGE_SHARE_ID.into(), 9);
        server.config.gifs_locked = true;
        send(&mut server, alice, SCENE_CHANNEL, &[9, 0, 0, 0, 6]);
        assert!(drain_outbox(&server).is_empty(), "an animation");
        send(&mut server, alice, SCENE_CHANNEL, &message(10));
        assert!(!received(&server, bob, SCENE_CHANNEL).is_empty());
    }

    #[test]
    fn locked_clips_are_not_relayed_for_players() {
        let (mut server, admin, alice, bob) = server_with_players();
        server.net_ids.insert(CLIP_SHARE_ID.into(), 9);
        server.config.video_clips_locked = true;
        let offer = [9, 0, 0, 0, 1];
        send(&mut server, alice, SCENE_CHANNEL, &offer);
        assert!(received(&server, bob, SCENE_CHANNEL).is_empty());
        send(&mut server, admin, SCENE_CHANNEL, &offer);
        assert_eq!(received(&server, bob, SCENE_CHANNEL).len(), 1);
    }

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
        server.send_relay_state(bob);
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
        for (addr, x) in [(admin, 0.0), (alice, 0.0), (bob, 25.0)] {
            server.peers.get_mut(&addr).unwrap().position = Some([x, 0.0, 0.0]);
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
            [admin, bob].map(|to| sent.iter().filter(|(addr, _)| *addr == to).count())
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

    #[test]
    fn shares_reach_everyone_and_joiners_once() {
        let (mut server, _, alice, bob) = server_with_players();
        drop_sphere(&mut server, alice, "s");
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 3, "the sharer gets it back too");
        let message = share("s", SHARE_TEXT, "hello", "");
        send(&mut server, bob, CONTENT_SHARE_CHANNEL, &message);
        assert!(drain_outbox(&server).is_empty(), "the id is taken");
        server.send_relay_state(bob);
        let replayed = &drain_outbox(&server)[0].1;
        assert_eq!(replayed[CHANNELED_HEADER..], sent[0].1[CHANNELED_HEADER..]);
    }

    #[test]
    fn shares_are_checked_before_they_are_relayed() {
        let (mut server, admin, alice, _) = server_with_players();
        let long_id = "x".repeat(65);
        let long_text = "x".repeat(MAX_TEXT_LENGTH + 1);
        let long_password = "x".repeat(MAX_PASSWORD_LENGTH + 1);
        for (id, kind, url, password) in [
            ("", SHARE_PROP, "u", ""),
            (&long_id, SHARE_PROP, "u", ""),
            ("s", SHARE_PROP, "u", &long_password),
            ("s", SHARE_CAMERA_PRESET + 1, "u", ""),
            ("s", SHARE_LINK, "javascript:alert(1)", ""),
            ("s", SHARE_TEXT, " \n", ""),
            ("s", SHARE_TEXT, &long_text, ""),
            ("s", SHARE_FOLDER, "nonsense", ""),
            ("s", SHARE_SETTING, "nonsense", ""),
            ("s", SHARE_PORTAL, "e.io:4296", "60"),
        ] {
            let message = share(id, kind, url, password);
            send(&mut server, alice, CONTENT_SHARE_CHANNEL, &message);
            assert!(server.spheres.is_empty(), "type {kind}: {url:.40}");
        }
        for lifetime in ["", "86401"] {
            let message = share("s", SHARE_PORTAL, "e.io:4296", lifetime);
            send(&mut server, admin, CONTENT_SHARE_CHANNEL, &message);
        }
        assert!(server.spheres.is_empty());
        server.config.props_locked = true;
        let folder = "basis-folder:1\nid\tKit\n0\thttps://e.io/a\tp\n1\thttps://e.io/b\tp";
        let message = share("s", SHARE_FOLDER, folder, "");
        send(&mut server, alice, CONTENT_SHARE_CHANNEL, &message);
        assert!(server.spheres.is_empty(), "a folder may not smuggle a prop");
        send(&mut server, admin, CONTENT_SHARE_CHANNEL, &message);
        assert_eq!(server.spheres.len(), 1);
        server.config.props_locked = false;
        server.config.max_spheres = 1;
        drop_sphere(&mut server, alice, "a");
        let message = share("b", SHARE_TEXT, "hi", "");
        send(&mut server, alice, CONTENT_SHARE_CHANNEL, &message);
        assert!(!server.spheres.contains_key("b"));
    }

    #[test]
    fn removing_a_share_follows_the_csharp_rules() {
        let (mut server, admin, alice, bob) = server_with_players();
        send(&mut server, bob, CONTENT_SHARE_CHANNEL, &cleanup("stale"));
        let sent = drain_outbox(&server);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, bob, "only the requester still shows it");
        drop_sphere(&mut server, admin, "protected");
        drop_sphere(&mut server, alice, "a");
        send(
            &mut server,
            bob,
            CONTENT_SHARE_CHANNEL,
            &cleanup("protected"),
        );
        assert!(server.spheres.contains_key("protected"));
        server.config.content_removal_locked = true;
        send(&mut server, bob, CONTENT_SHARE_CHANNEL, &cleanup("a"));
        assert!(server.spheres.contains_key("a"));
        server.config.content_removal_locked = false;
        send(&mut server, bob, CONTENT_SHARE_CHANNEL, &cleanup("a"));
        assert!(!server.spheres.contains_key("a"));
        send(
            &mut server,
            admin,
            CONTENT_SHARE_CHANNEL,
            &cleanup("protected"),
        );
        assert!(server.spheres.is_empty());
    }

    #[test]
    fn shares_expire_after_their_sharer_left_and_portals_on_their_own() {
        let (mut server, admin, alice, bob) = server_with_players();
        (
            server.config.sphere_leave_timeout,
            server.config.sphere_deletion_timer,
        ) = (60, 0);
        for (id, lifetime) in [("timed", "60"), ("persistent", "0")] {
            let message = share(id, SHARE_PORTAL, "e.io:4296", lifetime);
            send(&mut server, admin, CONTENT_SHARE_CHANNEL, &message);
        }
        drop_sphere(&mut server, alice, "a");
        drop_sphere(&mut server, bob, "b");
        leave(&mut server, alice);
        let after = |seconds| Instant::now() + Duration::from_secs(seconds);
        server.expire_spheres(after(59));
        assert_eq!(server.spheres.len(), 4);
        server.expire_spheres(after(61));
        let mut left: Vec<_> = server.spheres.keys().cloned().collect();
        left.sort();
        assert_eq!(left, ["b", "persistent"]);
        server.config.sphere_leave_timeout = 0;
        leave(&mut server, bob);
        leave(&mut server, admin);
        assert_eq!(server.spheres.keys().collect::<Vec<_>>(), ["persistent"]);
    }

    #[test]
    fn creators_freeze_objects_and_moderators_lock_them() {
        let (mut server, admin, alice, bob) = server_with_players();
        let load = client_load(0, "p", [false; 4], 0);
        server.handle_load_resource(alice, &load).unwrap();
        drain_outbox(&server);
        let modify = |is_static, static_admin| ModifyResource {
            id: "p".into(),
            mode: 1,
            is_static,
            static_admin,
            transform: vec![7; 40],
            ..Default::default()
        };
        let mut apply = |from, is_static, admin| {
            let request = modify(is_static, admin).build();
            send(&mut server, from, MODIFY_RESOURCE_CHANNEL, &request);
            let stored = parse_resource_summary(&server.resources["p"]).unwrap();
            let told = received(&server, bob, MODIFY_RESOURCE_CHANNEL);
            (stored.is_static, stored.static_admin, told.len())
        };
        assert_eq!(apply(bob, true, false), (false, false, 0));
        assert_eq!(apply(alice, true, false), (true, false, 1));
        assert_eq!(apply(alice, true, false), (true, false, 0), "unchanged");
        assert_eq!(apply(alice, false, true), (true, false, 0));
        assert_eq!(apply(admin, false, true), (true, true, 1), "implies static");
        assert_eq!(apply(alice, false, false), (true, true, 0));
        assert_eq!(apply(admin, false, false), (false, false, 1));
    }
}
