//! Who is connected, and what they may do.

use super::*;

/// What players may only do so often, each counted on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Limit {
    Chat,
    Typing,
    Grab,
    PuckMove,
    PuckState,
    PermissionQuery,
    AvatarChange,
    Ownership,
    LoadResource,
    AvatarRate,
    TalkMode,
    MuteState,
    Shutter,
    Countdown,
    CrashReport,
}

impl Limit {
    /// How often per second, and how often in a row. `None` if there is no limit.
    fn rate(self, c: &ServerConfig) -> Option<(f32, f32)> {
        let configured = |rate: f32, burst: i32| {
            (rate > 0.0 || burst > 0).then(|| (rate.max(0.0), burst.max(1) as f32))
        };
        match self {
            Self::Chat => Some((2.0, 6.0)),
            Self::Typing => Some((2.0, 8.0)),
            Self::Grab => Some((8.0, 16.0)),
            Self::PuckMove => Some((40.0, 60.0)),
            Self::PuckState => Some((10.0, 20.0)),
            Self::PermissionQuery => Some((10.0, 60.0)),
            Self::AvatarChange => configured(c.avatar_changes_per_second, c.avatar_change_burst),
            Self::Ownership => {
                configured(c.ownership_requests_per_second, c.ownership_request_burst)
            }
            Self::LoadResource => configured(c.load_resources_per_second, c.load_resource_burst),
            Self::AvatarRate | Self::TalkMode | Self::MuteState => {
                configured(c.state_changes_per_second, c.state_change_burst)
            }
            Self::Shutter | Self::Countdown => {
                configured(c.camera_events_per_second, c.camera_event_burst)
            }
            Self::CrashReport => configured(c.crash_reports_per_second, c.crash_report_burst),
        }
    }
}

/// What players load, each kind with a lock of its own.
#[derive(Debug, Clone, Copy)]
pub(super) enum Content {
    Avatar,
    Prop,
    World,
    Server,
}

pub(super) struct Peer {
    pub id: u16,
    pub connected_at: Instant,
    /// Has been let in; until then only the login itself is handled.
    pub authenticated: bool,
    /// The DID is proven, not just claimed. Without identity checks nobody is, and nobody has
    /// any permissions.
    pub verified: bool,
    /// Position in the order of admission; the oldest session of a DID makes room for a new one.
    pub admitted: u64,
    pub preauth_drops: u32,
    pub errors: u32,
    pub did: String,
    /// Protocol version of the client.
    pub version: u16,
    pub metadata: ClientMetadata,
    pub capabilities: u8,
    /// C# `ClientAvatarChangeMessage`, for players who join later.
    pub avatar_change: Vec<u8>,
    pub position: Option<[f32; 3]>,
    /// What the login signature must cover.
    pub transcript: Option<Vec<u8>>,
    /// Who hears this player, as last reported by them. Nobody until they have.
    pub voice_recipients: Vec<u16>,
    /// Ids of the plugin messages the client wants, once it has said so.
    pub subscribed: Option<Vec<u16>>,
    pub rates: HashMap<Limit, Bucket<f32>>,
    pub scene_egress: relays::Egress,
    pub avatar_egress: relays::Egress,
    pub image_egress: relays::Egress,
    /// What they shared is to stay when they leave.
    pub keeps_media: bool,
    /// Kicked or banned, so nothing of theirs stays.
    pub expelled: bool,
    /// Storage requests without an answer yet.
    pub storing: usize,
}

impl Peer {
    pub fn new(id: u16) -> Self {
        Self {
            id,
            connected_at: Instant::now(),
            authenticated: false,
            verified: false,
            admitted: 0,
            preauth_drops: 0,
            errors: 0,
            did: String::new(),
            version: 0,
            metadata: ClientMetadata::default(),
            capabilities: 0,
            avatar_change: vec![0; 4 + BODY_FIT_BYTES],
            position: None,
            transcript: None,
            voice_recipients: Vec::new(),
            subscribed: None,
            rates: HashMap::new(),
            scene_egress: Default::default(),
            avatar_egress: Default::default(),
            image_egress: Default::default(),
            keeps_media: false,
            expelled: false,
            storing: 0,
        }
    }
}

fn auth_timeout_ms(configured: u64, population: usize) -> u64 {
    let extra = (population as u64).saturating_mul(12).min(45_000);
    configured.max(1).saturating_add(extra)
}

/// A text as the payload of a message.
pub(super) fn text(text: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_string(text);
    w.into_vec()
}

impl Server {
    /// Everybody who has been let in, in the order of their ids.
    pub(super) fn players(&self) -> Vec<u16> {
        let peers = self.peers.values().filter(|peer| peer.authenticated);
        let mut players: Vec<u16> = peers.map(|peer| peer.id).collect();
        players.sort_unstable();
        players
    }

    /// Somebody who has been let in.
    pub(super) fn player(&self, id: u16) -> Option<&Peer> {
        self.peers.get(&id).filter(|peer| peer.authenticated)
    }

    pub(super) fn is_here(&self, id: u16) -> bool {
        self.player(id).is_some()
    }

    /// A connected player who proved to be `uuid`.
    pub(super) fn session_of(&self, uuid: &str) -> Option<u16> {
        let mut peers = self.peers.values();
        peers
            .find(|peer| peer.authenticated && peer.verified && peer.did == uuid)
            .map(|peer| peer.id)
    }

    pub(super) fn is_verified(&self, id: u16) -> bool {
        self.peers.get(&id).is_some_and(|peer| peer.verified)
    }

    /// Whether a player has a permission.
    pub(super) fn may(&self, id: u16, node: &str) -> bool {
        self.peers
            .get(&id)
            .is_some_and(|peer| peer.verified && self.permissions.effective(&peer.did).has(node))
    }

    /// Whether an admin has locked something for this player.
    pub(super) fn is_locked_for(&self, locked: bool, player: u16, bypass: &str) -> bool {
        locked && !(self.is_here(player) && self.may(player, bypass))
    }

    /// What to tell a player who may not load this right now because an admin has locked it.
    pub(super) fn load_refusal(&self, from: u16, content: Content) -> Option<String> {
        let c = &self.config;
        let (locked, bypass, name) = match content {
            Content::Avatar => (c.avatars_locked, nodes::BYPASS_AVATAR_LOCK, "Avatar"),
            Content::Prop => (c.props_locked, nodes::BYPASS_PROP_LOCK, "Prop"),
            Content::World => (c.worlds_locked, nodes::BYPASS_WORLD_LOCK, "World"),
            Content::Server => (c.servers_locked, nodes::BYPASS_SERVER_LOCK, "Server share"),
        };
        let refused = locked && !self.may(from, bypass);
        refused.then(|| format!("{name} loading is currently disabled by an admin."))
    }

    /// Counts one use against a rate limit; `false` if there have been too many.
    pub(super) fn allowed(&mut self, id: u16, limit: Limit) -> bool {
        let Some((rate, burst)) = limit.rate(&self.config) else {
            return true;
        };
        self.peers.get_mut(&id).is_some_and(|peer| {
            let now = Instant::now();
            let bucket = peer.rates.entry(limit).or_insert(Bucket::new(burst, now));
            bucket
                .refill(burst, now, |seconds| seconds * rate)
                .take(1.0)
        })
    }

    /// Who inherits what a leaver had: whoever has been here longest.
    pub(super) fn heir(&self) -> Option<u16> {
        let here = self.peers.values().filter(|peer| peer.authenticated);
        here.min_by_key(|peer| peer.admitted).map(|peer| peer.id)
    }

    /// C# `HandlePeerDisconnected`: ends a session and tells the others.
    pub(super) fn remove_peer(&mut self, id: u16) {
        let Some(peer) = self.take_peer(id) else {
            return;
        };
        if !peer.authenticated {
            info!(
                "Peer {id} was not in AuthenticatedPeers (likely rejected before auth completed)."
            );
            return;
        }
        // Who came after them knows them from the list they got.
        self.announce_arrivals();
        info!("Peer removed: {id}");
        let signals = self.p2p.remove_peer(id);
        self.send_signals(signals);
        let keeps = self.config.keep_shared_media_on_leave || peer.keeps_media;
        let heir = self.heir().filter(|_| keeps && !peer.expelled);
        self.leave_images(id, heir);
        self.leave_clips(id, heir);
        self.leave_hosting(id);
        self.keys.ledger.remove_peer(id);
        self.flush_keys();
        self.leave_screens(id);
        if let Some(storage) = self.storage.as_ref().filter(|_| peer.verified) {
            storage.forget(&peer.did);
        }
        self.leave_cameras(id);
        self.leave_spheres(id);
        self.release_player_objects(&peer.did, id);
        self.broadcast_reliable_all(DISCONNECTION_CHANNEL, &id.to_le_bytes());
        info!("Player {id} removed and cleaned up.");
    }

    /// Takes a peer out of the table and forgets everything stored under its id, which another
    /// player may get later. Every removal goes through here.
    pub(super) fn take_peer(&mut self, id: u16) -> Option<Peer> {
        let peer = self.peers.remove(&id)?;
        self.net.forget(id);
        self.announce_mode.remove(&id);
        self.shout_mode.remove(&id);
        self.full_quality.remove(&id);
        self.opus.own_bitrates.remove(&id);
        self.avatars.movements.remove(&id);
        for movement in self.avatars.movements.values_mut() {
            movement.forget(id);
        }
        for other in self.peers.values_mut() {
            other.voice_recipients.retain(|hearer| *hearer != id);
        }
        self.status.players().retain(|player| player.id != id);
        Some(peer)
    }

    /// C# `RejectWithReason(NetPeer)`: disconnects a peer that had been accepted.
    pub(super) fn disconnect_peer(&mut self, id: u16, reason: &str) {
        if self.peers.contains_key(&id) {
            self.net.disconnect(id, &text(reason), &self.config);
            error!("Rejected after accept with reason: {reason}");
            self.remove_peer(id);
        }
    }

    pub(super) fn reap_stale_peers(&mut self, now: Instant) {
        let mut stale = self.players();
        stale.retain(|id| self.net.is_stale(*id, now, &self.config));
        for id in stale {
            self.remove_peer(id);
        }
    }

    pub(super) fn reap_auth_timeouts(&mut self) {
        let timeout = Duration::from_millis(auth_timeout_ms(
            self.config.auth_validation_timeout_ms,
            self.peers.len(),
        ));
        let now = Instant::now();
        let expired: Vec<(u16, String)> = self
            .peers
            .values()
            .filter(|p| !p.authenticated && now.duration_since(p.connected_at) >= timeout)
            .map(|p| (p.id, p.did.clone()))
            .collect();
        for (id, did) in expired {
            info!("Authentication timeout for {did}.");
            self.disconnect_peer(id, "Authentication timeout");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_timeout_scales_with_population_like_csharp() {
        assert_eq!(auth_timeout_ms(9000, 0), 9000);
        assert_eq!(auth_timeout_ms(9000, 1), 9012);
        assert_eq!(auth_timeout_ms(9000, 1000), 21_000);
        assert_eq!(auth_timeout_ms(9000, 10_000), 54_000);
        assert_eq!(auth_timeout_ms(1, 1), 13);
    }

    #[test]
    fn rate_limits_allow_a_burst_and_can_be_switched_off() {
        let mut config = ServerConfig::default();
        let count = |config: &ServerConfig, limit: Limit| {
            let Some((rate, burst)) = limit.rate(config) else {
                return usize::MAX;
            };
            let now = Instant::now();
            let mut bucket = Bucket::new(burst, now);
            let spent = (0..10_000).take_while(|_| bucket.take(1.0)).count();
            let later = now + Duration::from_secs(1);
            let refilled = bucket.refill(burst, later, |seconds| seconds * rate);
            assert!(rate < 1.0 || refilled.take(1.0));
            spent
        };
        for (limit, burst) in [
            (Limit::Chat, 6),
            (Limit::Typing, 8),
            (Limit::Grab, 16),
            (Limit::AvatarChange, 10),
            (Limit::Ownership, 4096),
            (Limit::TalkMode, 30),
            (Limit::Shutter, 15),
            (Limit::CrashReport, 20),
        ] {
            assert_eq!(count(&config, limit), burst, "{limit:?}");
        }
        config.avatar_change_burst = 0;
        assert_eq!(count(&config, Limit::AvatarChange), 1);
        config.avatar_changes_per_second = 0.0;
        assert_eq!(count(&config, Limit::AvatarChange), usize::MAX);
    }
}
