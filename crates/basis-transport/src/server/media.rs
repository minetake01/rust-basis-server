//! What pictures and clips have in common: the server keeps them, speaks about them on the channel
//! for scenes, and passes them on when their sharer leaves.

use super::*;

/// In a handover: nobody gets them.
pub(super) const NOBODY: u16 = u16::MAX;

impl Server {
    /// Tells everybody who now owns what a player shared.
    pub(super) fn announce_heir(&mut self, share: &str, op: u8, leaver: u16, heir: Option<u16>) {
        let heir = heir.unwrap_or(NOBODY);
        let notice = [&[op][..], &leaver.to_le_bytes(), &heir.to_le_bytes()].concat();
        for player in self.players() {
            self.send_media(player, share, player, notice.clone());
        }
    }

    /// Sends a message of the server about shared media, as if it came from the player `stamp`.
    /// The relay never lets a player pose as the receiver, so clients trust their own id.
    pub(super) fn send_media(&mut self, to: u16, share: &str, stamp: u16, payload: Vec<u8>) {
        let Some((_, &message_index)) = self.player(to).zip(self.net_ids.get(share)) else {
            return;
        };
        let scene = SceneData {
            message_index,
            recipients: Vec::new(),
            payload,
        };
        let message = build_server_scene_data(stamp, &scene);
        self.send_reliable(to, DIRECT_SCENE_CHANNEL, &message);
    }

    /// Packets of shared media still waiting to be sent to a player.
    pub(super) fn media_backlog(&self, player: u16) -> usize {
        self.net
            .waiting(player, DIRECT_SCENE_CHANNEL, RELIABLE_ORDERED)
    }

    pub(super) fn set_media_persistence(&mut self, from: u16, keep: bool) {
        if let Some(peer) = self.peers.get_mut(&from) {
            peer.keeps_media = keep;
        }
    }
}
