//! Worlds and props, who owns which object, and network ids: ports of C#
//! `BasisNetworkResourceManagement`, `BasisNetworkOwnership` and `BasisNetworkIDDatabase`.

use super::preloads::{SWAP_CLEAR_ALL, SWAP_KEEP_ALL, SWAP_WORLDS};
use super::*;
use crate::content_keys::{self, SERVER};

/// Load strategies of C# `LocalLoadResource`.
const SYNCHRONIZED: u8 = 2;
const PREDOWNLOAD: u8 = 3;
const SYNCHRONIZED_CLEAR_ALL: u8 = 4;
const SYNCHRONIZED_KEEP_ALL: u8 = 5;

impl Server {
    pub(super) fn handle_load_resource(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        if !self.is_verified(from) || !self.allowed(from, Limit::LoadResource) {
            return Ok(());
        }
        let mut request = Resource::parse(payload)?;
        let c = &self.config;
        let too_long =
            |text: &str, most: i32| most > 0 && text.encode_utf16().count() > most as usize;
        let peer = &self.peers[&from];
        let (id, uuid) = (peer.id, peer.did.clone());
        if too_long(&request.id, c.max_resource_id_length)
            || too_long(&request.password, c.max_resource_password_length)
            || too_long(&request.url, c.max_resource_url_length)
        {
            warn!("resources.tooLong" => "Dropped a load request from {uuid} with an id, password or URL over the length limit.");
            return Ok(());
        }
        let (kind, locked, bypass, node) = match request.mode {
            0 => (
                "Prop",
                c.props_locked,
                basis_permissions::NODE_RESOURCE_LOCK_BYPASS_PROP,
                "basis.resource.load.prop",
            ),
            1 => (
                "World",
                c.worlds_locked,
                basis_permissions::NODE_RESOURCE_LOCK_BYPASS_WORLD,
                "basis.resource.load.world",
            ),
            mode => {
                error!("Missing Mode {mode}");
                return Ok(());
            }
        };
        if locked && !self.may(from, bypass) {
            info!("{kind} loading is globally disabled. Rejected request from {uuid}");
            let reply = format!("{kind} loading is currently disabled by an admin.");
            self.send_back(from, &reply);
            return Ok(());
        }
        if !self.may(from, node) {
            error!("Invalid Request To Load {kind} From {uuid}");
            return Ok(());
        }
        let moderator = self.may(from, admin::PROTECTION);
        // What a client may not decide: the creator is the sender, and only a moderator's object
        // is protected and may persist or be static.
        request.creator = uuid;
        request.admin_locked = moderator;
        request.persistent &= moderator;
        request.is_static &= moderator;
        request.static_admin &= moderator;
        request.password = content_keys::stamp(&request.password, id);
        self.load_resource(request, id);
        Ok(())
    }

    /// Loads an object whose sender may do so.
    pub(super) fn load_resource(&mut self, mut resource: Resource, requester: u16) {
        let id = resource.id.clone();
        if resource.strategy == PREDOWNLOAD {
            self.take_custody(&mut resource);
            self.broadcast_reliable_all(LOAD_RESOURCE_CHANNEL, &resource.build());
            self.start_predownload(resource, requester);
            return;
        }
        let swap = match resource.strategy {
            SYNCHRONIZED => Some(SWAP_WORLDS),
            SYNCHRONIZED_CLEAR_ALL => Some(SWAP_CLEAR_ALL),
            SYNCHRONIZED_KEEP_ALL => Some(SWAP_KEEP_ALL),
            _ => None,
        };
        let creator = &resource.creator;
        let most = match self.config.max_loaded_resources_per_player {
            most @ 1.. => most as usize,
            _ => 4096,
        };
        let own = || self.resource_ids(|loaded| loaded.creator == *creator);
        if !creator.is_empty() && own().len() >= most {
            error!("Creator {creator} reached the per-player loaded-object limit ({most}); dropping {id}.");
            return;
        }
        let known = self.resources.contains_key(&id);
        if self.sync_loads.contains_key(&id) || known && swap.is_none() {
            error!("resources.214" => "Already have Object Loaded With {id}");
            return;
        }
        if swap.is_some() {
            // Clients only know the plain synchronized strategy; the swap comes at the end.
            resource.strategy = SYNCHRONIZED;
        }
        self.take_custody(&mut resource);
        self.predownloads.fulfil(&resource);
        self.broadcast_reliable_all(LOAD_RESOURCE_CHANNEL, &resource.build());
        if !known {
            info!("Adding Object {id}");
            self.resources.insert(id, resource.clone());
            self.publish_worlds();
        }
        if let Some(swap) = swap {
            self.start_sync_load(&resource, requester, swap);
        }
    }

    /// Keeps the list the REST API shows in step.
    pub(super) fn publish_worlds(&self) {
        let worlds = self.resources.values().filter(|loaded| loaded.mode == 1);
        let worlds = worlds
            .map(|world| basis_health::WorldSnapshot {
                net_id: world.id.clone(),
                url: world.url.clone(),
                persistent: world.persistent,
                admin_locked: world.admin_locked,
                strategy: world.strategy,
            })
            .collect();
        if let Ok(mut shown) = self.health_worlds.lock() {
            *shown = worlds;
        }
    }

    /// C# `BasisServerHandleEvents.UnloadResource`. The kind of object comes from the stored
    /// record: the one in the request is only repeated to the others.
    pub(super) fn handle_unload_resource(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let (mode, id) = parse_unload_resource(payload)?;
        if self.may_unload(from, &id) {
            self.unload(&id, mode);
        }
        Ok(())
    }

    fn may_unload(&self, from: SocketAddr, id: &str) -> bool {
        let Some(target) = self.resources.get(id) else {
            info!("resources.unload.gone" => "Nothing to unload, already gone: [{id}]");
            return false;
        };
        let node = match target.mode {
            0 => "basis.resource.unload.prop",
            1 => "basis.resource.unload.world",
            _ => return false,
        };
        if !self.may(from, node) {
            return false;
        }
        if self.may(from, admin::PROTECTION) {
            return true;
        }
        if target.admin_locked {
            return false;
        }
        let uuid = &self.peers[&from].did;
        if !uuid.is_empty() && *uuid == target.creator {
            return true;
        }
        if self.config.content_removal_locked {
            warn!("{from} tried to unload [{id}] they did not create while content removal is locked.");
            return false;
        }
        if self.sync_loads.contains_key(id) {
            warn!("{from} tried to cancel synchronized load [{id}], only an admin or the player who started it can.");
            return false;
        }
        true
    }

    /// Removes an object and tells every client, including the one that asked: the echo is what
    /// makes its own copy disappear.
    pub(super) fn unload(&mut self, id: &str, mode: u8) {
        if self.remove_resource(id, mode) {
            self.forget_saved(id);
            self.cancel_sync_load(id);
        }
    }

    pub(super) fn unload_all(&mut self, ids: &[String]) {
        for id in ids {
            if let Some(mode) = self.resources.get(id).map(|loaded| loaded.mode) {
                self.unload(id, mode);
            }
        }
    }

    /// Removes an object that is not wanted right now. If it is saved, it stays so.
    pub(super) fn replace_resource(&mut self, id: &str) {
        if let Some(mode) = self.resources.get(id).map(|loaded| loaded.mode) {
            self.remove_resource(id, mode);
            if !self.saved_files.contains_key(id) {
                self.custody.remove(id);
            }
        }
    }

    fn remove_resource(&mut self, id: &str, mode: u8) -> bool {
        if self.resources.remove(id).is_none() {
            return false;
        }
        info!("Removing Object {id}");
        self.publish_worlds();
        self.broadcast_reliable_all(UNLOAD_RESOURCE_CHANNEL, &build_unload_resource(mode, id));
        true
    }

    /// Ids of the loaded objects `select` picks.
    pub(super) fn resource_ids(&self, select: impl Fn(&Resource) -> bool) -> Vec<String> {
        let chosen = self.resources.values().filter(|loaded| select(loaded));
        chosen.map(|loaded| loaded.id.clone()).collect()
    }

    /// C# `SendOutAllResources`: a late joiner waits on a running synchronized load, and
    /// gets a finished one as an immediate load because no spawn signal will follow.
    pub(super) fn resources_for_joiner(&mut self, player: u16) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::with_capacity(self.resources.len());
        for id in self.resource_ids(|_| true) {
            let loading = self.join_sync_load(&id, player);
            let mut resource = self.resources[&id].clone();
            if resource.strategy == SYNCHRONIZED && !loading {
                resource.strategy = 0;
            }
            out.push((LOAD_RESOURCE_CHANNEL, resource.build()));
            if let Some(state) = self.saved_state_of(&resource) {
                out.push((MODIFY_RESOURCE_CHANNEL, state));
            }
        }
        out
    }

    // ---- worlds loaded by the server

    pub(super) fn flush_world_commands(&mut self) {
        let commands = self.world_commands.lock();
        let commands = commands.map_or_else(|_| Vec::new(), |mut list| std::mem::take(&mut *list));
        for command in commands {
            self.run_world_command(command);
        }
        let now = Instant::now();
        let (due, waiting) = std::mem::take(&mut self.delayed_worlds)
            .into_iter()
            .partition(|(at, _)| *at <= now);
        self.delayed_worlds = waiting;
        for (_, world) in due {
            self.load_resource(world, SERVER);
        }
    }

    fn run_world_command(&mut self, command: basis_health::WorldCommand) {
        use basis_health::WorldCommand;
        match command {
            WorldCommand::Load {
                net_id,
                url,
                password,
                persistent,
                strategy,
            } => {
                let world = Resource::by_server(&net_id, &url, &password, persistent, strategy);
                self.load_resource(world, SERVER);
            }
            WorldCommand::Unload { net_id } => self.unload(&net_id, 1),
            WorldCommand::Announce {
                target: Some(uuid),
                message,
            } => {
                if let Some((_, addr)) = self.session_of(&uuid) {
                    self.send_back(addr, &message);
                }
            }
            WorldCommand::Announce {
                target: None,
                message,
            } => self.announce(&message),
            WorldCommand::Switch {
                net_id,
                url,
                password,
                persistent,
                announce,
                delay_seconds,
            } => {
                if !announce.is_empty() {
                    self.announce(&announce);
                }
                let world = Resource::by_server(&net_id, &url, &password, persistent, SYNCHRONIZED);
                let delay = Duration::from_secs(u64::from(delay_seconds));
                self.delayed_worlds.push((Instant::now() + delay, world));
            }
            WorldCommand::Clear => {
                for world in self.resource_ids(|object| object.mode == 1) {
                    self.replace_resource(&world);
                }
                self.sync_loads.clear();
                let clear = [admin::Mode::ClearAllScenes as u8];
                self.broadcast_reliable_all(ADMIN_CHANNEL, &clear);
            }
        }
    }

    fn announce(&mut self, message: &str) {
        let notice = build_admin_text(ADMIN_MESSAGE_ALL, message);
        self.broadcast_reliable_all(ADMIN_CHANNEL, &notice);
    }

    // ---- ownership

    /// Asks for the owner of an object, or takes it; an object nobody owns goes to whoever asks.
    pub(super) fn handle_ownership(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
        take: bool,
    ) -> Result<(), String> {
        let node = if take {
            "basis.ownership.transfer"
        } else {
            "basis.ownership.get"
        };
        if !self.may(from, node) || !self.allowed(from, Limit::Ownership) {
            return Ok(());
        }
        let (_, object) = parse_ownership(payload)?;
        let id = self.peers[&from].id;
        let most = self.config.max_ownership_entries;
        let full = most > 0 && self.ownership.len() >= most as usize;
        let owner = match self.ownership.get_mut(&object) {
            Some(owner) => {
                if take {
                    *owner = id;
                }
                *owner
            }
            None if full => {
                warn!("ownership.full" => "Ownership table is full ({most} objects); refusing new object {object}.");
                0
            }
            None => {
                self.ownership.insert(object.clone(), id);
                id
            }
        };
        let answer = build_ownership(owner, &object);
        if take {
            self.broadcast_reliable_all(CHANGE_CURRENT_OWNER_CHANNEL, &answer);
        } else {
            self.send_reliable(from, CHANGE_CURRENT_OWNER_CHANNEL, &answer);
        }
        Ok(())
    }

    pub(super) fn handle_release_ownership(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        if !self.may(from, "basis.ownership.remove") {
            return Ok(());
        }
        let (_, object) = parse_ownership(payload)?;
        let id = self.peers[&from].id;
        if self.ownership.get(&object) == Some(&id) {
            self.ownership.remove(&object);
            let notice = build_ownership(id, &object);
            self.broadcast_reliable_all(REMOVE_CURRENT_OWNER_CHANNEL, &notice);
        }
        Ok(())
    }

    // ---- network ids

    pub(super) fn handle_net_id(&mut self, from: SocketAddr, payload: &[u8]) -> Result<(), String> {
        if payload.is_empty() {
            return Ok(());
        }
        let name = parse_net_id(payload)?;
        if name.is_empty() {
            return Ok(());
        }
        if let Some(id) = self.net_ids.get(&name) {
            let answer = build_net_id(&name, *id);
            self.send_reliable(from, NET_ID_ASSIGN_CHANNEL, &answer);
            return Ok(());
        }
        let most = match self.config.max_network_ids_per_player {
            most @ 1.. => most as usize,
            _ => 32768,
        };
        let uuid = self.peers[&from].did.clone();
        let own = self.net_id_counts.entry(uuid).or_default();
        let Ok(id) = u16::try_from(self.net_ids.len()) else {
            error!("netid.86" => "NetID space exhausted (65535 ids assigned since the server was last empty); dropping request for {name}.");
            return Ok(());
        };
        if *own >= most {
            // Said once: the count then is above the limit.
            if *own == most {
                *own += 1;
                let id = self.peers[&from].id;
                error!("netid.66" => "Peer {id} reached the per-player network-id limit ({most}); dropping registration for {name} and further ids this session.");
            }
            return Ok(());
        }
        *own += 1;
        let notice = build_net_id(&name, id);
        self.net_ids.insert(name, id);
        self.broadcast_reliable_all(NET_ID_ASSIGN_CHANNEL, &notice);
        Ok(())
    }

    // ---- departures

    /// For a player already removed from `peers`: their temporary objects go, and what they owned
    /// passes to the player who has been here longest.
    pub(super) fn release_player_objects(&mut self, uuid: &str, player: u16) {
        self.leave_downloads(player);
        if !uuid.is_empty() && self.session_of(uuid).is_none() {
            for own in self.resource_ids(|object| !object.persistent && object.creator == uuid) {
                self.replace_resource(&own);
            }
        }
        let Some(heir) = self.heir() else {
            self.reset_objects();
            return;
        };
        let mut notices = Vec::new();
        for (object, owner) in &mut self.ownership {
            if *owner == player {
                *owner = heir;
                notices.push(build_ownership(heir, object));
            }
        }
        for notice in notices {
            self.broadcast_reliable_all(CHANGE_CURRENT_OWNER_CHANNEL, &notice);
        }
    }

    /// Nobody is connected any more.
    fn reset_objects(&mut self) {
        info!("Resetting BasisNetworkIDDatabase...");
        self.net_ids.clear();
        self.net_id_counts.clear();
        self.ownership.clear();
        self.reset_spheres();
        for temporary in self.resource_ids(|object| !object.persistent) {
            self.replace_resource(&temporary);
        }
        info!("Database reset complete. Counter set to -1.");
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    fn world(id: &str, strategy: u8) -> Vec<u8> {
        Resource::by_server(id, "u", "", false, strategy).build()
    }

    fn players() -> (Server, SocketAddr, SocketAddr, SocketAddr) {
        let (mut server, admin, alice, bob) = server_with_players();
        server.config.worlds_locked = false;
        (server, admin, alice, bob)
    }

    fn load(server: &mut Server, from: SocketAddr, id: &str, strategy: u8) {
        server
            .handle_load_resource(from, &world(id, strategy))
            .unwrap();
    }

    fn unload(server: &mut Server, from: SocketAddr, id: &str) {
        server
            .handle_unload_resource(from, &build_unload_resource(1, id))
            .unwrap();
    }

    fn loaded(server: &Server) -> Vec<&str> {
        let mut ids: Vec<&str> = server.resources.keys().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn loads_and_unloads_are_echoed_to_who_asked() {
        // The client only spawns and removes objects when the server says so.
        let (mut server, admin, _, _) = players();
        load(&mut server, admin, "w", 0);
        let sent = sent_on(&server, admin, LOAD_RESOURCE_CHANNEL);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0][0], 1, "a world");
        unload(&mut server, admin, "w");
        let sent = sent_on(&server, admin, UNLOAD_RESOURCE_CHANNEL);
        assert_eq!(sent, [build_unload_resource(1, "w")]);
        unload(&mut server, admin, "w");
        assert!(drain_outbox(&server).is_empty(), "already gone");
    }

    #[test]
    fn synchronized_loads_appear_when_everybody_reported() {
        let (mut server, admin, alice, bob) = players();
        for (id, strategy, swap) in [("a", 4, SWAP_CLEAR_ALL), ("b", 5, SWAP_KEEP_ALL)] {
            load(&mut server, admin, id, strategy);
            let stored = &server.resources[id];
            assert_eq!((stored.strategy, stored.admin_locked), (SYNCHRONIZED, true));
            let mut report = |from, ready| {
                drain_outbox(&server);
                let mut w = Writer::new();
                w.put_string(id);
                w.put_bool(ready);
                server.handle_preload_ready(from, w.as_slice()).unwrap();
                sent_on(&server, bob, SPAWN_PRELOADED_CHANNEL)
            };
            assert!(report(admin, false).is_empty());
            assert!(report(admin, true).is_empty(), "counts once");
            assert!(report(alice, true).is_empty());
            assert_eq!(report(bob, false), [build_spawn_preloaded(id, swap)]);
        }
        assert_eq!(loaded(&server), ["a", "b"]);
    }

    #[test]
    fn replacing_a_loading_world_cancels_it() {
        let (mut server, admin, _, _) = players();
        load(&mut server, admin, "a", 2);
        load(&mut server, admin, "b", 2);
        server.finish_sync_load("b");
        assert!(server.sync_loads.is_empty());
        assert_eq!(loaded(&server), ["b"]);
    }

    #[test]
    fn late_joiners_wait_or_load_immediately() {
        let (mut server, admin, _, _) = players();
        load(&mut server, admin, "a", 2);
        let strategy = |server: &mut Server, player| {
            let messages = server.resources_for_joiner(player);
            Resource::parse(&messages[0].1).unwrap().strategy
        };
        assert_eq!(strategy(&mut server, 9), 2);
        assert!(server.sync_loads["a"].waiting.contains_key(&9));
        server.finish_sync_load("a");
        assert_eq!(strategy(&mut server, 10), 0);
    }

    #[test]
    fn unloading_needs_the_permission_for_the_stored_kind() {
        let (mut server, _, alice, bob) = players();
        load(&mut server, alice, "w", 0);
        let node = "basis.resource.unload.world";
        server.permissions.set_group_node("default", node, false);
        // Claiming mode 0 must not select the prop permission.
        server
            .handle_unload_resource(bob, &build_unload_resource(0, "w"))
            .unwrap();
        assert_eq!(loaded(&server), ["w"]);
    }

    #[test]
    fn protected_objects_need_the_protection_permission() {
        let (mut server, admin, alice, _) = players();
        load(&mut server, admin, "w", 0);
        unload(&mut server, alice, "w");
        assert_eq!(loaded(&server), ["w"]);
        unload(&mut server, admin, "w");
        assert!(loaded(&server).is_empty());
    }

    #[test]
    fn removal_lock_and_running_loads_are_left_to_the_creator() {
        let (mut server, admin, alice, bob) = players();
        for (locked, strategy) in [(true, 0), (false, 2)] {
            server.config.content_removal_locked = locked;
            for owner in [alice, admin] {
                load(&mut server, alice, "w", strategy);
                unload(&mut server, bob, "w");
                assert_eq!(loaded(&server), ["w"], "strategy {strategy}");
                unload(&mut server, owner, "w");
                assert!(loaded(&server).is_empty(), "strategy {strategy}");
                assert!(server.sync_loads.is_empty());
            }
        }
        // Otherwise anyone with the permission may unload, as in C#.
        load(&mut server, alice, "w", 0);
        unload(&mut server, bob, "w");
        assert!(loaded(&server).is_empty());
    }

    #[test]
    fn the_server_decides_the_creator() {
        let (mut server, _, alice, _) = players();
        // `world` claims "server" as the creator.
        load(&mut server, alice, "w", 0);
        let stored = &server.resources["w"];
        assert_eq!(stored.creator, "did:key:alice");
        assert_eq!((&stored.url[..], &stored.id[..]), ("u", "w"));
    }

    #[test]
    fn loads_never_replace_a_stored_object() {
        let (mut server, admin, alice, _) = players();
        load(&mut server, admin, "w", 0);
        let before = server.resources["w"].clone();
        drain_outbox(&server);
        for (strategy, announced) in [(0, false), (9, false), (2, true)] {
            load(&mut server, alice, "w", strategy);
            assert_eq!(server.resources["w"], before);
            assert_eq!(!drain_outbox(&server).is_empty(), announced);
        }
    }

    #[test]
    fn requests_over_a_limit_are_dropped() {
        let (mut server, admin, alice, _) = players();
        let whole = world("w", 0);
        for length in 0..whole.len() {
            assert!(server
                .handle_load_resource(admin, &whole[..length])
                .is_err());
        }
        server.config.max_resource_id_length = 3;
        load(&mut server, alice, "four", 0);
        assert!(loaded(&server).is_empty());
        server.config.max_loaded_resources_per_player = 2;
        for id in ["a", "b", "c"] {
            load(&mut server, alice, id, 0);
        }
        assert_eq!(loaded(&server), ["a", "b"]);
        load(&mut server, admin, "d", 0);
        assert_eq!(loaded(&server), ["a", "b", "d"], "a limit of each player");
        server.config.load_resources_per_second = 1.0;
        server.config.load_resource_burst = 1;
        server.peers.get_mut(&admin).unwrap().rates.clear();
        load(&mut server, admin, "e", 0);
        load(&mut server, admin, "f", 0);
        assert_eq!(loaded(&server), ["a", "b", "d", "e"]);
    }

    #[test]
    fn clear_all_under_the_removal_lock_only_clears_own_objects() {
        let (mut server, admin, alice, bob) = players();
        for (from, id) in [(alice, "own"), (bob, "other"), (admin, "protected")] {
            load(&mut server, from, id, 0);
        }
        server.config.content_removal_locked = true;
        load(&mut server, alice, "new", 4);
        server.finish_sync_load("new");
        assert_eq!(loaded(&server), ["new", "other", "protected"]);
    }

    #[test]
    fn only_moderators_may_make_objects_persistent_or_static() {
        let (mut server, admin, alice, _) = players();
        for (from, id, allowed) in [(alice, "a", false), (admin, "b", true)] {
            for mode in [0, 1] {
                let id = format!("{id}{mode}");
                let request = client_load(mode, &id, [true; 4], 0);
                server.handle_load_resource(from, &request).unwrap();
                let stored = &server.resources[&id];
                let flags = [
                    stored.admin_locked,
                    stored.persistent,
                    stored.is_static,
                    stored.static_admin,
                ];
                assert_eq!(flags, [allowed; 4]);
            }
        }
    }

    #[test]
    fn a_leaver_takes_temporary_objects_but_persistent_ones_outlive_everybody() {
        let (mut server, admin, alice, bob) = players();
        for (from, id, persist) in [
            (admin, "kept", true),
            (alice, "alice", false),
            (bob, "bob", false),
        ] {
            let request = client_load(0, id, [persist, false, false, false], 0);
            server.handle_load_resource(from, &request).unwrap();
        }
        drain_outbox(&server);
        leave(&mut server, alice);
        assert_eq!(
            sent_on(&server, bob, UNLOAD_RESOURCE_CHANNEL),
            [build_unload_resource(0, "alice")],
            "clients remove a prop only when told mode 0"
        );
        leave(&mut server, admin);
        assert_eq!(loaded(&server), ["bob", "kept"]);
        leave(&mut server, bob);
        assert_eq!(loaded(&server), ["kept"]);
    }

    #[test]
    fn objects_stay_while_the_player_has_another_session() {
        let (mut server, _, alice, _) = players();
        let second = add_peer(&mut server, 4, "did:key:alice");
        load(&mut server, alice, "w", 0);
        leave(&mut server, alice);
        assert_eq!(loaded(&server), ["w"]);
        leave(&mut server, second);
        assert!(loaded(&server).is_empty());
    }

    #[test]
    fn unfinished_logins_neither_reset_nor_keep_the_session() {
        let (mut server, admin, alice, bob) = players();
        load(&mut server, admin, "w", 0);
        let pending = add_peer(&mut server, 9, "did:key:test");
        server.peers.get_mut(&pending).unwrap().authenticated = false;
        for addr in [alice, bob, admin] {
            leave(&mut server, addr);
        }
        assert!(loaded(&server).is_empty());
    }

    #[test]
    fn a_synchronized_load_nobody_waits_for_keeps_the_persistent_world() {
        let (mut server, admin, alice, bob) = players();
        leave(&mut server, alice);
        leave(&mut server, bob);
        let old = client_load(1, "old", [true, false, false, false], 0);
        server.handle_load_resource(admin, &old).unwrap();
        load(&mut server, admin, "new", 2);
        leave(&mut server, admin);
        assert!(server.sync_loads.is_empty());
        assert_eq!(loaded(&server), ["old"]);
    }

    #[test]
    fn owned_objects_pass_to_the_longest_connected_player() {
        let (mut server, admin, alice, bob) = players();
        for (addr, order) in [(admin, 1), (alice, 3), (bob, 2)] {
            server.peers.get_mut(&addr).unwrap().admitted = order;
        }
        server.ownership.insert("ball".into(), 1);
        server.ownership.insert("hat".into(), 2);
        drain_outbox(&server);
        leave(&mut server, admin);
        assert_eq!((server.ownership["ball"], server.ownership["hat"]), (3, 2));
        let told = sent_on(&server, alice, CHANGE_CURRENT_OWNER_CHANNEL);
        assert_eq!(told, [build_ownership(3, "ball")]);
    }

    #[test]
    fn free_objects_go_to_who_asks_and_owned_ones_to_who_takes() {
        let (mut server, _, alice, bob) = players();
        let mut own = |from, take| {
            let request = build_ownership(9, "ball");
            server.handle_ownership(from, &request, take).unwrap();
            server.ownership["ball"]
        };
        assert_eq!(
            (own(alice, false), own(bob, false), own(bob, true)),
            (2, 2, 3)
        );
        server.config.max_ownership_entries = 1;
        drain_outbox(&server);
        let request = build_ownership(0, "hat");
        server.handle_ownership(alice, &request, true).unwrap();
        assert!(!server.ownership.contains_key("hat"));
        let told = sent_on(&server, bob, CHANGE_CURRENT_OWNER_CHANNEL);
        assert_eq!(told, [build_ownership(0, "hat")]);
    }

    #[test]
    fn network_ids_count_up_from_zero_and_are_limited_per_player() {
        let (mut server, _, alice, bob) = players();
        server.config.max_network_ids_per_player = 2;
        for (from, name) in [
            (alice, "a"),
            (alice, "b"),
            (alice, "c"),
            (bob, "d"),
            (bob, "a"),
        ] {
            let mut w = Writer::new();
            w.put_string(name);
            server.handle_net_id(from, w.as_slice()).unwrap();
        }
        let mut ids: Vec<(&str, u16)> = server
            .net_ids
            .iter()
            .map(|(name, id)| (name.as_str(), *id))
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, [("a", 0), ("b", 1), ("d", 2)]);
    }

    #[test]
    fn worlds_loaded_by_the_server_are_protected() {
        let (mut server, _, alice, _) = players();
        let command = basis_health::WorldCommand::Load {
            net_id: "rest".into(),
            url: "u".into(),
            password: String::new(),
            persistent: false,
            strategy: 0,
        };
        server.world_commands.lock().unwrap().push(command);
        server.flush_world_commands();
        unload(&mut server, alice, "rest");
        assert_eq!(loaded(&server), ["rest"]);
        assert!(server.health_worlds.lock().unwrap()[0].admin_locked);
    }
}
