//! Short messages between players: the events channel, chat, direct connections and traffic figures.
//! Ports of C# `BasisServerEventsRouter`, the `Handlers/*` classes and `BasisNetworkChat`.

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
    pub(super) fn handle_event(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(payload);
        let kind = r.get_u8()?;
        let id = from;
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
                if self.is_here(target) {
                    let message = event(kind, id, &[u8::from(blocked)]);
                    self.send_reliable(target, EVENTS_CHANNEL, &message);
                }
            }
            RECORD_REQUEST | RECORD_CONSENT => {
                let length = if kind == RECORD_CONSENT { 2 } else { 1 };
                if let (Ok(target), Ok(body)) = (r.get_u16(), r.get_bytes(length)) {
                    if self.is_here(target) {
                        self.send_reliable(target, EVENTS_CHANNEL, &event(kind, id, body));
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

    fn handle_grab(&mut self, from: u16, r: &mut Reader<'_>) -> Result<(), String> {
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
            .and_then(|peer| peer.position)
            .filter(|_| op == START);
        let head = [&[JIGGLE_GRAB, op][..], &from.to_le_bytes()].concat();
        let message = [&head[..], body].concat();
        for to in self.players() {
            let far = match (grabbed_at, self.peers[&to].position) {
                (Some(there), Some(here)) => distance(there, here) > GRAB_RELEVANCE_METERS,
                _ => false,
            };
            if to != from && (to == grabbed || !far) {
                self.send_reliable(to, EVENTS_CHANNEL, &message);
            }
        }
        Ok(())
    }

    /// Stores an error a client ran into, once per player and kind.
    fn handle_error_report(&mut self, from: u16, r: &mut Reader<'_>) {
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
    // ---- chat

    fn is_chat_blocked(&self, from: u16) -> bool {
        self.is_verified(from) && self.mutes.is_text_muted(&self.peers[&from].did)
            || self.is_locked_for(self.config.text_chat_locked, from, nodes::BYPASS_CHAT_LOCK)
    }

    pub(super) fn handle_chat(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        if !self.allowed(from, Limit::Chat) || self.is_chat_blocked(from) {
            return Ok(());
        }
        let (text, sound) = parse_chat(payload)?;
        let text = basis_protocol::wordfilter::filter(&text, &self.blocked_words);
        let message = build_server_chat(from, &text, sound);
        self.broadcast_except(from, CHAT_CHANNEL, &message);
        Ok(())
    }

    // ---- direct connections

    pub(super) fn handle_p2p(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let signal = basis_p2p::Signal::parse(payload)?;
        let here: HashSet<u16> = self.players().into_iter().collect();
        let id = from;
        let locked = self.config.direct_connect_locked;
        let may_request = !self.is_locked_for(locked, id, nodes::GLOBAL_LOCK);
        let is_here = |player| here.contains(&player);
        let out = self.p2p.handle(id, signal, may_request, is_here);
        self.send_signals(out);
        Ok(())
    }

    pub(super) fn send_signals(&mut self, signals: Vec<(u16, basis_p2p::Signal)>) {
        for (to, signal) in signals {
            if self.is_here(to) {
                self.send_reliable(to, basis_p2p::P2P_CHANNEL, &signal.build());
            }
        }
    }
    // ---- traffic figures

    pub(super) fn handle_statistics(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        if !self.may(from, nodes::STATISTICS) {
            return Ok(());
        }
        self.net.traffic.recording = Reader::new(payload).get_bool()?;
        if self.net.traffic.recording {
            let figures = self.net.traffic.take();
            self.send_reliable(from, STATISTICS_CHANNEL, &figures);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::net::packet::CHANNELED_HEADER;

    fn say(server: &mut Server, from: u16, body: &[u8]) -> Vec<(u16, Vec<u8>)> {
        drain_outbox(server);
        let _ = server.handle_event(from, body);
        drain_outbox(server)
    }

    /// Delivery method and body of the one message `to` got.
    fn heard(sent: &[(u16, Vec<u8>)], to: u16) -> Option<(u8, Vec<u8>)> {
        let mut own = sent.iter().filter(|(id, _)| *id == to);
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
        for (id, x) in [(admin, 0.0), (alice, 0.0), (bob, 100.0)] {
            server.peers.get_mut(&id).unwrap().position = Some([x, 0.0, 0.0]);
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
