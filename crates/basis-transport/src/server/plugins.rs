//! Plugin messages: features with a name of their own that share a few channels. Clients say which
//! ones they take. A port of C# `BasisServerMessageRegistry`.

use super::*;

impl Server {
    pub(super) fn handle_registry(&mut self, from: u16, payload: &[u8]) {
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
            self.keys.ledger.subscribe(id, keys);
            self.flush_keys();
            self.show_screens(id);
            if downloads {
                self.welcome_to_downloads(id);
            }
        }
    }

    pub(super) fn handle_plugin_message(
        &mut self,
        from: u16,
        payload: &[u8],
    ) -> Result<(), String> {
        let (id, body) = payload.split_first_chunk::<2>().ok_or("no message id")?;
        match u16::from_le_bytes(*id) {
            hosting::ledger::MESSAGE_ID => self.handle_hosting(from, body),
            content_keys::MESSAGE_ID => {
                self.keys.ledger.handle(from, body);
                self.flush_keys();
            }
            screens::CONTROL_ID => self.handle_screen_control(from, body),
            screens::MEDIA_ID => self.handle_screen_media(from, body),
            preloads::MESSAGE_ID => self.handle_predownload(from, body),
            _ => return Err("unknown plugin message".into()),
        }
        Ok(())
    }

    /// The plugin messages this server knows, in the order C# registers them.
    pub(super) fn plugin_messages() -> [(u16, u8, &'static str); 5] {
        [
            (hosting::ledger::MESSAGE_ID, hosting::ledger::MESSAGE_NAME),
            (content_keys::MESSAGE_ID, content_keys::MESSAGE_NAME),
            (screens::CONTROL_ID, screens::CONTROL_NAME),
            (screens::MEDIA_ID, screens::MEDIA_NAME),
            (preloads::MESSAGE_ID, preloads::MESSAGE_NAME),
        ]
        .map(|(id, name)| (id, PLUGIN_RELIABLE_CHANNEL, name))
    }

    /// Whether a player takes a plugin message. Until they have said what they take, that is all.
    pub(super) fn is_subscribed(&self, player: u16, id: u16) -> bool {
        self.player(player).is_some_and(|peer| {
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
        if self.is_subscribed(player, id) {
            self.send_reliable(player, PLUGIN_RELIABLE_CHANNEL, message);
        }
    }
}
