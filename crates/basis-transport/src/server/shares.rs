//! Content players put into the room for others to pick up: a port of C# `BasisNetworkContentShare`.

use super::*;
use basis_protocol::share::*;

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

impl Server {
    pub(super) fn handle_content_share(&mut self, from: u16, payload: &[u8]) -> Result<(), String> {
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

    fn handle_share_drop(&mut self, from: u16, share: &ContentShare) {
        if !self.may(from, nodes::CREATE_SHARE) {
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
            if !self.may(from, nodes::CREATE_PORTAL) {
                self.send_back(from, "You do not have permission to drop portals.");
                return;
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
        let locked = |kind: &u8| match *kind {
            SHARE_AVATAR => self.load_refusal(from, Content::Avatar),
            SHARE_PROP => self.load_refusal(from, Content::Prop),
            SHARE_WORLD => self.load_refusal(from, Content::World),
            SHARE_SERVER => self.load_refusal(from, Content::Server),
            _ => None,
        };
        if let Some(refusal) = kinds.iter().find_map(locked) {
            self.send_back(from, &refusal);
            return;
        }
        let protected = self.may(from, nodes::PROTECTION);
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

    fn handle_share_cleanup(&mut self, from: u16, id: &str) {
        let requester = from;
        let Some(sphere) = self.spheres.get(id) else {
            // Only the requester still shows it.
            let cleanup = build_share_cleanup(requester, id);
            self.send_reliable(from, CONTENT_SHARE_CHANNEL, &cleanup);
            return;
        };
        if !self.may(from, nodes::DELETE_SHARE) {
            self.send_back(from, "You do not have permission to remove shared content.");
            return;
        }
        let is_sharer = sphere.left.is_none() && sphere.sharer == requester;
        if !is_sharer && !self.may(from, nodes::PROTECTION) {
            if sphere.protected {
                self.send_back(
                    from,
                    "This was shared by a protected player, so only they or a moderator can remove it.",
                );
                return;
            }
            if self.config.content_removal_locked {
                self.send_back(
                    from,
                    "An admin has locked removing other players' content, so only the player who shared this can remove it.",
                );
                return;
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

    /// Nobody is connected any more: only persistent portals stay.
    pub(super) fn reset_spheres(&mut self) {
        self.spheres.retain(|_, sphere| sphere.portal == Some(0));
    }

    /// Shared content for a player who just joined.
    pub(super) fn send_spheres(&mut self, to: u16) {
        let messages = self.spheres.values().map(|sphere| sphere.message.clone());
        for message in messages.collect::<Vec<_>>() {
            self.send_reliable(to, CONTENT_SHARE_CHANNEL, &message);
        }
    }

    /// What a player already removed from `peers` shared.
    pub(super) fn leave_spheres(&mut self, player: u16) {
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
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::net::packet::CHANNELED_HEADER;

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

    fn drop_sphere(server: &mut Server, from: u16, id: &str) {
        let message = share(id, SHARE_PROP, "https://e.io/a", "pw");
        send(server, from, CONTENT_SHARE_CHANNEL, &message);
        assert!(server.spheres.contains_key(id));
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
        server.send_spheres(bob);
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
}
