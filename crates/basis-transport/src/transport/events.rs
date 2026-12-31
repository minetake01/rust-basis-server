//! Short messages between players: the events channel, voice, chat, direct connections and plugin
//! messages. Ports of C# `BasisServerEventsRouter`, the `Handlers/*` classes, the voice half of
//! `BasisServerHandleEvents`, `BasisNetworkChat` and `BasisServerMessageRegistry`.

use super::*;

const SHUTTER: u8 = 0;
const COUNTDOWN: u8 = 1;
const TEMP_BLOCK: u8 = 2;
const AVATAR_RATE: u8 = 3;
const TALK_MODE: u8 = 4;
const MUTE_STATE: u8 = 5;
const TYPING: u8 = 6;
const ERROR_REPORT: u8 = 7;
const RECORD_REQUEST: u8 = 8;
const RECORD_CONSENT: u8 = 9;
const JIGGLE_GRAB: u8 = 10;
pub(super) const CAMERA_PUCK: u8 = 11;

/// Grabs further away than this from a player are none of their business.
const GRAB_RELEVANCE_METERS: f32 = 64.0;

/// `[event][player][body]`, as every event looks to the others.
fn event(kind: u8, player: u16, body: &[u8]) -> Vec<u8> {
    [&[kind][..], &player.to_le_bytes(), body].concat()
}

impl Server {
    pub(super) fn handle_event(&mut self, from: SocketAddr, payload: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(payload);
        let kind = r.get_u8()?;
        let id = self.peers[&from].id;
        match kind {
            SHUTTER => {
                if self.allowed(from, Limit::Shutter) {
                    let message = event(kind, id, &[]);
                    self.broadcast_as(from, EVENTS_CHANNEL, &message, SEQUENCED);
                }
            }
            COUNTDOWN => {
                if self.allowed(from, Limit::Countdown) {
                    let message = event(kind, id, &[r.get_u8()?]);
                    self.broadcast_as(from, EVENTS_CHANNEL, &message, SEQUENCED);
                }
            }
            AVATAR_RATE | TALK_MODE | MUTE_STATE => {
                let (limit, length) = match kind {
                    AVATAR_RATE => (Limit::AvatarRate, 2),
                    TALK_MODE => (Limit::TalkMode, 1),
                    _ => (Limit::MuteState, 1),
                };
                if self.allowed(from, limit) {
                    let message = event(kind, id, r.get_bytes(length)?);
                    self.broadcast_except(from, EVENTS_CHANNEL, &message);
                }
            }
            TYPING => {
                let typing = r.get_bool()?;
                if self.allowed(from, Limit::Typing) && !self.is_chat_blocked(from) {
                    let message = event(kind, id, &[u8::from(typing)]);
                    self.broadcast_as(from, EVENTS_CHANNEL, &message, SEQUENCED);
                }
            }
            TEMP_BLOCK => {
                let (target, blocked) = (r.get_u16()?, r.get_bool()?);
                if let Some(to) = self.player(target) {
                    let message = event(kind, id, &[u8::from(blocked)]);
                    self.send_reliable(to, EVENTS_CHANNEL, &message);
                }
            }
            RECORD_REQUEST | RECORD_CONSENT => {
                let length = if kind == RECORD_CONSENT { 2 } else { 1 };
                if let (Ok(target), Ok(body)) = (r.get_u16(), r.get_bytes(length)) {
                    if let Some(to) = self.player(target) {
                        self.send_reliable(to, EVENTS_CHANNEL, &event(kind, id, body));
                    }
                }
            }
            JIGGLE_GRAB => return self.handle_grab(from, &mut r),
            CAMERA_PUCK => return self.handle_puck_share(from, payload),
            ERROR_REPORT => self.handle_error_report(from, &mut r),
            _ => error!("events.57" => "Unknown EventsChannel event type: {kind}"),
        }
        Ok(())
    }

    fn handle_grab(&mut self, from: SocketAddr, r: &mut Reader<'_>) -> Result<(), String> {
        const START: u8 = 0;
        let op = r.get_u8()?;
        let length = match op {
            START => 16,
            1 => 5, // stop
            2 => 2, // deny
            _ => return Ok(()),
        };
        let body = r.get_bytes(length)?;
        if !self.allowed(from, Limit::Grab) {
            return Ok(());
        }
        let grabbed = u16::from_le_bytes([body[0], body[1]]);
        let grabbed_at = self
            .player(grabbed)
            .and_then(|addr| self.peers[&addr].position)
            .filter(|_| op == START);
        let head = [&[JIGGLE_GRAB, op][..], &self.peers[&from].id.to_le_bytes()].concat();
        let message = [&head[..], body].concat();
        for (id, to) in self.players() {
            let far = match (grabbed_at, self.peers[&to].position) {
                (Some(there), Some(here)) => distance(there, here) > GRAB_RELEVANCE_METERS,
                _ => false,
            };
            if to != from && (id == grabbed || !far) {
                self.send_reliable(to, EVENTS_CHANNEL, &message);
            }
        }
        Ok(())
    }

    /// Stores an error a client ran into, once per player and kind.
    fn handle_error_report(&mut self, from: SocketAddr, r: &mut Reader<'_>) {
        const MAX_PER_PLAYER: usize = 256;
        const MAX_PLAYERS: usize = 4096;
        let c = &self.config;
        if !c.crash_reporting_enabled || !c.has_file_support {
            return;
        }
        let most = c.max_crash_report_decompressed_kilobytes.max(1) as usize * 1024;
        if !self.allowed(from, Limit::CrashReport) {
            return;
        }
        let (Ok(severity), Ok(packed)) = (r.get_u8(), r.get_bytes_with_length()) else {
            return;
        };
        let mut parts = permission_compression::decompress(packed, 3, most).into_iter();
        let mut part = |length| dotnet::truncate(&parts.next().unwrap_or_default(), length);
        let (system, message, stack) = (part(usize::MAX), part(2000), part(12_000));
        let peer = &self.peers[&from];
        let mut hasher = std::hash::DefaultHasher::new();
        let first_line = stack.split('\n').next().unwrap_or_default();
        (severity, &system, &message, first_line).hash(&mut hasher);
        if self.crash_seen.len() >= MAX_PLAYERS && !self.crash_seen.contains_key(&peer.did) {
            self.crash_seen.clear();
        }
        let seen = self.crash_seen.entry(peer.did.clone()).or_default();
        if seen.len() >= MAX_PER_PLAYER || !seen.insert(hasher.finish()) {
            return;
        }
        let severity = match severity {
            1 => "exception",
            2 => "crash",
            _ => "error",
        };
        let mut line = format!(
            "{{\"timeUtc\":\"{}\"",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
        );
        for (name, value) in [
            ("uuid", peer.did.as_str()),
            ("displayName", &peer.metadata.display_name),
            ("platform", &peer.metadata.platform),
            ("severity", severity),
            ("system", &system),
            ("message", &message),
            ("stack", &stack),
        ] {
            line.push_str(&format!(",\"{name}\":\"{}\"", json_escape(value)));
        }
        line.push_str("}\n");
        if let Err(e) = logs::save_report(&self.config, &peer.did, &line) {
            warn!("errorReport.write" => "Error report from {} not saved: {e}", peer.did);
        }
    }

    // ---- voice

    /// C# `UpdateVoiceReceivers` and `UpdateVoiceReceiversInverted`. The list is resolved to the
    /// players present now; later arrivals are heard by nobody until the client sends it again.
    pub(super) fn handle_voice_recipients(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
        large: bool,
        inverted: bool,
    ) {
        let listed = parse_voice_recipients(payload, large);
        // An unreadable list leaves the previous one in place, or excludes nobody.
        if listed.is_none() && !inverted {
            return;
        }
        let listed = listed.unwrap_or_default();
        self.set_voice_recipients(from, |id, own| {
            if inverted {
                !own && !listed.contains(&id)
            } else {
                listed.contains(&id)
            }
        });
    }

    /// C# `UpdateVoiceReceiversBitfield`: bit N stands for player N.
    pub(super) fn handle_voice_bitfield(&mut self, from: SocketAddr, payload: &[u8]) {
        let Ok(bits) = Reader::new(payload).get_bytes_with_length() else {
            return;
        };
        if bits.is_empty() {
            return;
        }
        self.set_voice_recipients(from, |id, own| {
            let byte = bits.get(usize::from(id / 8)).copied().unwrap_or(0);
            !own && byte >> (id % 8) & 1 == 1
        });
    }

    /// `hears` gets the id of each player and whether it is the speaker's own.
    fn set_voice_recipients(&mut self, from: SocketAddr, hears: impl Fn(u16, bool) -> bool) {
        let recipients = self
            .players()
            .into_iter()
            .filter(|(id, addr)| hears(*id, *addr == from))
            .map(|(id, _)| id)
            .collect();
        if let Some(peer) = self.peers.get_mut(&from) {
            peer.voice_recipients = recipients;
        }
    }

    /// C# `IsVoiceBlockedFor`: muted, or the voice lock is on and the player cannot bypass it.
    fn is_voice_blocked(&self, from: SocketAddr) -> bool {
        self.is_verified(from) && self.mutes.is_voice_muted(&self.peers[&from].did)
            || self.is_locked_for(
                self.config.voice_chat_locked,
                self.peers[&from].id,
                nodes::BYPASS_VOICE_LOCK,
            )
    }

    pub(super) fn handle_voice(&mut self, from: SocketAddr, payload: &[u8]) -> Result<(), String> {
        if self.is_voice_blocked(from) {
            return Ok(());
        }
        let (sequence, silence, frame) = parse_voice(payload)?;
        let speaker = &self.peers[&from];
        let id = speaker.id;
        let message = build_server_voice(id, sequence, silence, &frame);
        let hearers = self.players().into_iter().filter(|(hearer, _)| {
            speaker.voice_recipients.contains(hearer) && !self.p2p.is_offloaded(id, *hearer)
        });
        for (_, to) in hearers.collect::<Vec<_>>() {
            self.send_unreliable(to, voice_channel(id), &message);
        }
        Ok(())
    }

    pub(super) fn handle_announcement(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let id = self.peers[&from].id;
        if !self.announce_mode.contains(&id) || self.is_voice_blocked(from) {
            return Ok(());
        }
        let (sequence, silence, frame) = parse_voice(payload)?;
        let message = build_announce_voice(id, sequence, silence, &frame);
        self.broadcast_as(from, ANNOUNCE_VOICE_CHANNEL, &message, UNRELIABLE);
        Ok(())
    }

    // ---- chat

    fn is_chat_blocked(&self, from: SocketAddr) -> bool {
        self.is_verified(from) && self.mutes.is_text_muted(&self.peers[&from].did)
            || self.is_locked_for(
                self.config.text_chat_locked,
                self.peers[&from].id,
                nodes::BYPASS_CHAT_LOCK,
            )
    }

    pub(super) fn handle_chat(&mut self, from: SocketAddr, payload: &[u8]) -> Result<(), String> {
        if !self.allowed(from, Limit::Chat) || self.is_chat_blocked(from) {
            return Ok(());
        }
        let (text, sound) = parse_chat(payload)?;
        let text = basis_protocol::wordfilter::filter(&text, &self.blocked_words);
        let message = build_server_chat(self.peers[&from].id, &text, sound);
        self.broadcast_except(from, CHAT_CHANNEL, &message);
        Ok(())
    }

    // ---- direct connections

    pub(super) fn handle_p2p(&mut self, from: SocketAddr, payload: &[u8]) -> Result<(), String> {
        let signal = basis_p2p::Signal::parse(payload)?;
        let here: HashSet<u16> = self.players().iter().map(|(id, _)| *id).collect();
        let id = self.peers[&from].id;
        let locked = self.config.direct_connect_locked;
        let may_request = !self.is_locked_for(locked, id, nodes::GLOBAL_LOCK);
        let is_here = |player| here.contains(&player);
        let out = self.p2p.handle(id, signal, may_request, is_here);
        self.send_signals(out);
        Ok(())
    }

    pub(super) fn send_signals(&mut self, signals: Vec<(u16, basis_p2p::Signal)>) {
        for (to, signal) in signals {
            if let Some(addr) = self.player(to) {
                self.send_reliable(addr, basis_p2p::P2P_CHANNEL, &signal.build());
            }
        }
    }

    // ---- plugin messages

    pub(super) fn handle_registry(&mut self, from: SocketAddr, payload: &[u8]) {
        let mut r = Reader::new(payload);
        if r.get_u8() == Ok(REGISTRY_SUB_SUBSCRIBE) {
            let ids = parse_subscription(&mut r);
            let wants = |id| ids.contains(&id);
            let (keys, downloads) = (wants(content_keys::MESSAGE_ID), wants(preloads::MESSAGE_ID));
            let Some(peer) = self.peers.get_mut(&from) else {
                return;
            };
            let id = peer.id;
            peer.subscribed = Some(ids);
            self.content_keys.subscribe(id, keys);
            self.flush_keys();
            self.show_screens(id);
            if downloads {
                self.welcome_to_downloads(id);
            }
        }
    }

    pub(super) fn handle_plugin_message(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let (id, body) = payload.split_first_chunk::<2>().ok_or("no message id")?;
        match u16::from_le_bytes(*id) {
            avatar_hosting::MESSAGE_ID => self.handle_hosting(from, body),
            content_keys::MESSAGE_ID => {
                self.content_keys.handle(self.peers[&from].id, body);
                self.flush_keys();
            }
            screen_share::CONTROL_ID => self.handle_screen_control(from, body),
            screen_share::MEDIA_ID => self.handle_screen_media(from, body),
            preloads::MESSAGE_ID => self.handle_predownload(from, body),
            _ => return Err("unknown plugin message".into()),
        }
        Ok(())
    }

    /// The plugin messages this server knows, in the order C# registers them.
    pub(super) fn plugin_messages() -> [(u16, u8, &'static str); 5] {
        [
            (avatar_hosting::MESSAGE_ID, avatar_hosting::MESSAGE_NAME),
            (content_keys::MESSAGE_ID, content_keys::MESSAGE_NAME),
            (screen_share::CONTROL_ID, screen_share::CONTROL_NAME),
            (screen_share::MEDIA_ID, screen_share::MEDIA_NAME),
            (preloads::MESSAGE_ID, preloads::MESSAGE_NAME),
        ]
        .map(|(id, name)| (id, PLUGIN_RELIABLE_CHANNEL, name))
    }

    /// Whether a player takes a plugin message. Until they have said what they take, that is all.
    pub(super) fn is_subscribed(&self, player: u16, id: u16) -> bool {
        let peer = self.player(player).and_then(|addr| self.peers.get(&addr));
        peer.is_some_and(|peer| {
            let wanted = peer.subscribed.as_ref();
            wanted.is_none_or(|ids| ids.contains(&id))
        })
    }

    /// Players who have asked for a plugin message by name.
    pub(super) fn players_subscribed_to(&self, id: u16) -> Vec<u16> {
        let asked = |peer: &&Peer| peer.subscribed.as_ref().is_some_and(|s| s.contains(&id));
        let peers = self.peers.values().filter(|peer| peer.authenticated);
        peers.filter(asked).map(|peer| peer.id).collect()
    }

    /// Sends a plugin message, which starts with its id, to a player who takes it.
    pub(super) fn send_plugin(&mut self, player: u16, message: &[u8]) {
        let id = u16::from_le_bytes([message[0], message[1]]);
        if let Some(addr) = self
            .player(player)
            .filter(|_| self.is_subscribed(player, id))
        {
            self.send_reliable(addr, PLUGIN_RELIABLE_CHANNEL, message);
        }
    }

    // ---- traffic figures

    pub(super) fn handle_statistics(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        if !self.may(from, nodes::STATISTICS) {
            return Ok(());
        }
        self.traffic.recording = Reader::new(payload).get_bool()?;
        if self.traffic.recording {
            let figures = self.traffic.take();
            self.send_reliable(from, STATISTICS_CHANNEL, &figures);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    fn say(server: &mut Server, from: SocketAddr, body: &[u8]) -> Vec<(SocketAddr, Vec<u8>)> {
        drain_outbox(server);
        let _ = server.handle_event(from, body);
        drain_outbox(server)
    }

    /// Delivery method and body of the one message `to` got.
    fn heard(sent: &[(SocketAddr, Vec<u8>)], to: SocketAddr) -> Option<(u8, Vec<u8>)> {
        let mut own = sent.iter().filter(|(addr, _)| *addr == to);
        let (_, packet) = own.next()?;
        assert!(own.next().is_none());
        Some((packet[3] % 4, packet[CHANNELED_HEADER..].to_vec()))
    }

    #[test]
    fn events_are_relayed_without_what_does_not_belong_to_them() {
        let (mut server, admin, alice, bob) = server_with_players();
        for (sent, received, delivery) in [
            (&[SHUTTER, 9][..], &[SHUTTER, 2, 0][..], SEQUENCED),
            (&[COUNTDOWN, 5, 9], &[COUNTDOWN, 2, 0, 5], SEQUENCED),
            (&[AVATAR_RATE, 1, 2, 9], &[AVATAR_RATE, 2, 0, 1, 2], 2),
            (&[TALK_MODE, 3], &[TALK_MODE, 2, 0, 3], 2),
            (&[MUTE_STATE, 7], &[MUTE_STATE, 2, 0, 7], 2),
            (&[TYPING, 2], &[TYPING, 2, 0, 0], SEQUENCED),
        ] {
            let out = say(&mut server, alice, sent);
            let expected = Some((delivery, received.to_vec()));
            assert_eq!(heard(&out, bob), expected);
            assert_eq!(heard(&out, admin), expected);
            assert_eq!(heard(&out, alice), None);
        }
        for (sent, received) in [
            (&[TEMP_BLOCK, 3, 0, 1][..], &[TEMP_BLOCK, 2, 0, 1][..]),
            (&[RECORD_REQUEST, 3, 0, 4], &[RECORD_REQUEST, 2, 0, 4]),
            (&[RECORD_CONSENT, 3, 0, 4, 5], &[RECORD_CONSENT, 2, 0, 4, 5]),
        ] {
            let out = say(&mut server, alice, sent);
            assert_eq!(heard(&out, bob), Some((2, received.to_vec())));
            assert_eq!(out.len(), 1);
        }
    }

    #[test]
    fn events_that_are_cut_short_go_nowhere() {
        let (mut server, _, alice, _) = server_with_players();
        for whole in [
            &[COUNTDOWN, 5][..],
            &[TEMP_BLOCK, 3, 0, 1],
            &[AVATAR_RATE, 1, 2],
            &[TYPING, 1],
            &[RECORD_CONSENT, 3, 0, 4, 5],
            &[JIGGLE_GRAB, 1, 3, 0, 1, 1, 0],
        ] {
            for length in 0..whole.len() {
                assert!(say(&mut server, alice, &whole[..length]).is_empty());
            }
        }
    }

    #[test]
    fn grabs_reach_the_grabbed_and_those_near_them() {
        let (mut server, admin, alice, bob) = server_with_players();
        for (addr, x) in [(admin, 0.0), (alice, 0.0), (bob, 100.0)] {
            server.peers.get_mut(&addr).unwrap().position = Some([x, 0.0, 0.0]);
        }
        let grab = [&[JIGGLE_GRAB, 0, 3, 0][..], &[1; 14]].concat();
        let out = say(&mut server, alice, &grab);
        assert!(heard(&out, bob).is_some(), "it is them");
        assert!(heard(&out, admin).is_none(), "100 m away");
        let out = say(&mut server, alice, &[JIGGLE_GRAB, 1, 3, 0, 1, 1, 0]);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn typing_is_hidden_with_the_chat() {
        let (mut server, admin, alice, _) = server_with_players();
        server.config.text_chat_locked = true;
        assert!(say(&mut server, alice, &[TYPING, 1]).is_empty());
        assert_eq!(say(&mut server, admin, &[TYPING, 1]).len(), 2);
    }
}
