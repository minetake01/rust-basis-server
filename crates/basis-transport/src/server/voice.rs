//! Voice, and who hears it: the voice half of C# `BasisServerHandleEvents`.

use super::*;

impl Server {
    /// C# `UpdateVoiceReceivers` and `UpdateVoiceReceiversInverted`. The list is resolved to the
    /// players present now; later arrivals are heard by nobody until the client sends it again.
    pub(super) fn handle_voice_recipients(
        &mut self,
        from: u16,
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
    pub(super) fn handle_voice_bitfield(&mut self, from: u16, payload: &[u8]) {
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
    fn set_voice_recipients(&mut self, from: u16, hears: impl Fn(u16, bool) -> bool) {
        let recipients = self
            .players()
            .into_iter()
            .filter(|id| hears(*id, *id == from))
            .collect();
        if let Some(peer) = self.peers.get_mut(&from) {
            peer.voice_recipients = recipients;
        }
    }

    /// C# `IsVoiceBlockedFor`: muted, or the voice lock is on and the player cannot bypass it.
    fn is_voice_blocked(&self, from: u16) -> bool {
        self.is_verified(from) && self.mutes.is_voice_muted(&self.peers[&from].did)
            || self.is_locked_for(
                self.config.voice_chat_locked,
                from,
                nodes::BYPASS_VOICE_LOCK,
            )
    }

    pub(super) fn handle_voice(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        if self.is_voice_blocked(from) {
            return Ok(());
        }
        let (sequence, silence, frame) = parse_voice(payload)?;
        let speaker = &self.peers[&from];
        let id = speaker.id;
        let message = build_server_voice(id, sequence, silence, &frame);
        let hearers = self.players().into_iter().filter(|hearer| {
            speaker.voice_recipients.contains(hearer) && !self.p2p.is_offloaded(id, *hearer)
        });
        for to in hearers.collect::<Vec<_>>() {
            self.send_unreliable(to, voice_channel(id), &message);
        }
        Ok(())
    }

    pub(super) fn handle_announcement(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
        let id = from;
        if !self.announce_mode.contains(&id) || self.is_voice_blocked(from) {
            return Ok(());
        }
        let (sequence, silence, frame) = parse_voice(payload)?;
        let message = build_announce_voice(id, sequence, silence, &frame);
        self.broadcast_as(from, ANNOUNCE_VOICE_CHANNEL, &message, UNRELIABLE);
        Ok(())
    }
}
