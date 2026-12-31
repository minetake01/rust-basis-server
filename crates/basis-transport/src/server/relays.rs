//! Scene and avatar data, passed on unread: a port of C# `BasisNetworkingGeneric`.

use super::*;

/// Bytes a sender may have fanned out: two seconds' worth of the allowed rate. One wide relay may
/// overdraw it: requiring the whole charge to fit would stop that sender forever.
#[derive(Default)]
pub(super) struct Egress(Option<Bucket>);

impl Egress {
    /// `megabits` per second; zero or less means no limit.
    fn try_spend(&mut self, megabits: f64, bytes: usize, now: Instant) -> bool {
        if megabits <= 0.0 || bytes == 0 {
            return true;
        }
        let rate = megabits * 125_000.0;
        let burst = rate * 2.0;
        let bucket = self.0.get_or_insert(Bucket::new(burst, now));
        let bucket = bucket.refill(burst, now, |seconds| seconds * rate);
        bucket.overdraw(bytes as f64)
    }
}

impl Server {
    /// Everyone but the sender, or exactly the listed players.
    pub(super) fn relay_targets(&self, from: u16, recipients: &[u16]) -> Vec<u16> {
        self.players()
            .into_iter()
            .filter(|id| match recipients {
                [] => *id != from,
                listed => listed.contains(id),
            })
            .collect()
    }

    fn fan_out(&self, recipients: &[u16]) -> usize {
        match recipients.len() {
            0 => self.peers.values().filter(|p| p.authenticated).count() - 1,
            listed => listed,
        }
        .max(1)
    }

    pub(super) fn relay_scene(&mut self, from: u16, channel: u8, scene: &SceneData, delivery: u8) {
        let index = Some(scene.message_index);
        let is_image = self.net_ids.get(images::SHARE_ID).copied() == index;
        let is_clip = !is_image && self.net_ids.get(clips::SHARE_ID).copied() == index;
        if is_image {
            if self.is_blocked_animation(from, &scene.payload) {
                return;
            }
            self.observe_image(from, scene);
        }
        if is_clip {
            if self.is_blocked_clip(from, &scene.payload) {
                return;
            }
            let for_server = clips::is_for_server(from, &scene.recipients);
            self.observe_clip(from, &scene.payload, for_server);
            if for_server {
                return;
            }
        }
        let c = &self.config;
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
                self.net.send(to, channel, &relay, delivery);
            }
        }
    }

    fn is_too_large(&self, payload: &[u8]) -> bool {
        let most = self.config.max_relay_payload_bytes;
        most > 0 && payload.len() > most as usize
    }

    pub(super) fn relay_avatar_data(
        &mut self,
        from: u16,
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
            self.net.send(to, channel, &relay, delivery);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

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
                    server.dispatch(alice, channel, message, delivery);
                    let expected = [(delivery, vec![2, 0, 9, 0, 42])];
                    assert_eq!(received(&server, bob, channel), expected);
                }
            }
        }
        // [player][link][index][recipients: 1 and 2][payload]
        let avatar = [5, 0, 1, 2, 2, 0, 1, 0, 1, 0, 42];
        server.dispatch(alice, DIRECT_AVATAR_CHANNEL, &avatar, UNRELIABLE);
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
            server.net.drop_queues(bob);
            send(&mut server, alice, SCENE_CHANNEL, &message(1_000_000));
            relayed += usize::from(!drain_outbox(&server).is_empty());
        }
        assert!((8..12).contains(&relayed), "{relayed} of 40 relayed");
        server.net_ids.insert(images::SHARE_ID.into(), 9);
        server.config.gifs_locked = true;
        send(&mut server, alice, SCENE_CHANNEL, &[9, 0, 0, 0, 6]);
        assert!(drain_outbox(&server).is_empty(), "an animation");
        send(&mut server, alice, SCENE_CHANNEL, &message(10));
        assert!(!received(&server, bob, SCENE_CHANNEL).is_empty());
    }

    #[test]
    fn locked_clips_are_not_relayed_for_players() {
        let (mut server, admin, alice, bob) = server_with_players();
        server.net_ids.insert(clips::SHARE_ID.into(), 9);
        server.config.video_clips_locked = true;
        let offer = [9, 0, 0, 0, 1];
        send(&mut server, alice, SCENE_CHANNEL, &offer);
        assert!(received(&server, bob, SCENE_CHANNEL).is_empty());
        send(&mut server, admin, SCENE_CHANNEL, &offer);
        assert_eq!(received(&server, bob, SCENE_CHANNEL).len(), 1);
    }
}
