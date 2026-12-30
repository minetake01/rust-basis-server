//! Worlds and props, who owns which object, and network ids: ports of C#
//! `BasisNetworkResourceManagement`, `BasisNetworkPreloadResourceManagement`,
//! `BasisNetworkOwnership` and `BasisNetworkIDDatabase`.

use super::*;

/// Load strategies of C# `LocalLoadResource`.
const SYNCHRONIZED: u8 = 2;
const PREDOWNLOAD: u8 = 3;
const SYNCHRONIZED_CLEAR_ALL: u8 = 4;
const SYNCHRONIZED_KEEP_ALL: u8 = 5;

/// What a synchronized load replaces when it appears.
const SWAP_WORLDS: u8 = 0;
const SWAP_CLEAR_ALL: u8 = 1;
const SWAP_KEEP_ALL: u8 = 2;

const SYNCHRONIZED_TIMEOUT: Duration = Duration::from_secs(300);

/// An object that appears for everybody at once, when all have loaded it.
pub(super) struct SyncLoad {
    mode: u8,
    swap: u8,
    creator: String,
    pub(super) waiting: HashSet<u16>,
    /// Players who have it or could not load it.
    reported: HashSet<u16>,
    started: Instant,
}

impl Server {
    pub(super) fn handle_load_resource(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        if !self.is_verified(from) || !self.allowed(from, Limit::LoadResource) {
            return Ok(());
        }
        let request = parse_resource_summary(payload)?;
        let c = &self.config;
        let too_long =
            |text: &str, most: i32| most > 0 && text.encode_utf16().count() > most as usize;
        let peer = &self.peers[&from];
        let (id, uuid) = (peer.id, peer.did.clone());
        if too_long(&request.id, c.max_resource_id_length)
            || too_long(&request.password, c.max_resource_password_length)
            || too_long(&request.url, c.max_resource_url_length)
        {
            warn!("Dropped a load request from {uuid} with an id, password or URL over the length limit.");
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
        let stamped = content_keys::stamp_load_resource(payload, id);
        let resource = authorize_resource(&stamped, &uuid, moderator)?;
        self.load_resource(resource)
    }

    /// Loads an object whose sender may do so.
    fn load_resource(&mut self, mut resource: Vec<u8>) -> Result<(), String> {
        let summary = parse_resource_summary(&resource)?;
        let id = summary.id.clone();
        if summary.strategy == PREDOWNLOAD {
            self.broadcast_reliable_all(LOAD_RESOURCE_CHANNEL, &resource);
            return Ok(());
        }
        let swap = match summary.strategy {
            SYNCHRONIZED => Some(SWAP_WORLDS),
            SYNCHRONIZED_CLEAR_ALL => Some(SWAP_CLEAR_ALL),
            SYNCHRONIZED_KEEP_ALL => Some(SWAP_KEEP_ALL),
            _ => None,
        };
        let own = self.resource_ids(|loaded| loaded.creator == summary.creator);
        let most = match self.config.max_loaded_resources_per_player {
            most @ 1.. => most as usize,
            _ => 4096,
        };
        if own.len() >= most {
            let creator = &summary.creator;
            error!("Creator {creator} reached the per-player loaded-object limit ({most}); dropping {id}.");
            return Ok(());
        }
        let known = self.resources.contains_key(&id);
        if self.sync_loads.contains_key(&id) || known && swap.is_none() {
            error!("Already have Object Loaded With {id}");
            return Ok(());
        }
        if swap.is_some() {
            // Clients only know the plain synchronized strategy; the swap comes at the end.
            set_resource_fields(&mut resource, summary.admin_locked, SYNCHRONIZED)?;
        }
        if !known {
            info!("Adding Object {id}");
            self.resources.insert(id.clone(), resource.clone());
            self.publish_worlds();
        }
        self.broadcast_reliable_all(LOAD_RESOURCE_CHANNEL, &resource);
        if let Some(swap) = swap {
            let load = SyncLoad {
                mode: summary.mode,
                swap,
                creator: summary.creator,
                waiting: self.players().iter().map(|(id, _)| *id).collect(),
                reported: HashSet::new(),
                started: Instant::now(),
            };
            let nobody = load.waiting.is_empty();
            self.sync_loads.insert(id.clone(), load);
            if nobody {
                self.finish_sync_load(&id);
            }
        }
        Ok(())
    }

    /// Keeps the list the REST API shows in step.
    fn publish_worlds(&self) {
        let summaries = self.resources.values();
        let worlds = summaries
            .filter_map(|stored| parse_resource_summary(stored).ok())
            .filter(|summary| summary.mode == 1)
            .map(|world| basis_health::WorldSnapshot {
                net_id: world.id,
                url: world.url,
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
        let stored = self.resources.get(id);
        let Some(Ok(target)) = stored.map(|stored| parse_resource_summary(stored)) else {
            debug!("Nothing to unload, already gone: [{id}]");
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
    fn unload(&mut self, id: &str, mode: u8) {
        if self.resources.remove(id).is_none() {
            return;
        }
        info!("Removing Object {id}");
        self.sync_loads.remove(id);
        self.publish_worlds();
        self.broadcast_reliable_all(UNLOAD_RESOURCE_CHANNEL, &build_unload_resource(mode, id));
    }

    fn unload_all(&mut self, ids: &[String]) {
        for id in ids {
            // The mode is the first byte of a stored object.
            let stored = self.resources.get(id).and_then(|stored| stored.first());
            if let Some(mode) = stored.copied() {
                self.unload(id, mode);
            }
        }
    }

    /// Ids of the loaded objects `select` picks.
    fn resource_ids(&self, select: impl Fn(&ResourceSummary) -> bool) -> Vec<String> {
        self.resources
            .iter()
            .filter(|(_, stored)| parse_resource_summary(stored).is_ok_and(|s| select(&s)))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// C# `SendOutAllResources`: a late joiner waits on a running synchronized load, and
    /// gets a finished one as an immediate load because no spawn signal will follow.
    pub(super) fn resources_for_joiner(&mut self, player: u16) -> Vec<Vec<u8>> {
        let mut out = Vec::with_capacity(self.resources.len());
        for (id, stored) in &self.resources {
            let mut resource = stored.clone();
            if let Some(load) = self.sync_loads.get_mut(id) {
                load.reported.remove(&player);
                load.waiting.insert(player);
            } else if let Ok(summary) = parse_resource_summary(stored) {
                if summary.strategy == SYNCHRONIZED {
                    // Cannot fail: the summary above parsed these fields.
                    let _ = set_resource_fields(&mut resource, summary.admin_locked, 0);
                }
            }
            out.push(resource);
        }
        out
    }

    // ---- synchronized loads

    pub(super) fn handle_preload_ready(
        &mut self,
        from: SocketAddr,
        payload: &[u8],
    ) -> Result<(), String> {
        let (id, _ready) = parse_preload_ready(payload)?;
        let player = self.peers[&from].id;
        if let Some(load) = self.sync_loads.get_mut(&id) {
            load.waiting.remove(&player);
            load.reported.insert(player);
            if load.waiting.is_empty() {
                self.finish_sync_load(&id);
            }
        }
        Ok(())
    }

    pub(super) fn finish_sync_load(&mut self, id: &str) {
        let Some(load) = self.sync_loads.remove(id) else {
            return;
        };
        let replaced = match load.swap {
            SWAP_CLEAR_ALL => {
                // Players cannot clear protected objects, and under the removal lock only theirs.
                let moderator = self.permissions.effective(&load.creator);
                let moderator = moderator.has(admin::PROTECTION);
                let removal_locked = self.config.content_removal_locked;
                self.resource_ids(|other| {
                    let own = other.creator == load.creator;
                    moderator || !other.admin_locked && (!removal_locked || own)
                })
            }
            SWAP_WORLDS if load.mode == 1 => self.resource_ids(|other| other.mode == 1),
            _ => Vec::new(),
        };
        let replaced: Vec<String> = replaced.into_iter().filter(|other| other != id).collect();
        self.unload_all(&replaced);
        let signal = build_spawn_preloaded(id, load.swap);
        self.broadcast_reliable_all(SPAWN_PRELOADED_CHANNEL, &signal);
    }

    pub(super) fn finish_overdue_loads(&mut self) {
        let overdue = |load: &SyncLoad| load.started.elapsed() >= SYNCHRONIZED_TIMEOUT;
        self.finish_loads(overdue);
    }

    fn finish_loads(&mut self, done: impl Fn(&SyncLoad) -> bool) {
        let loads = self.sync_loads.iter().filter(|(_, load)| done(load));
        for id in loads.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            self.finish_sync_load(&id);
        }
    }

    fn leave_sync_loads(&mut self, player: u16) {
        // With nobody left to appear for, a load just stops being synchronized. Finishing it
        // would remove the worlds that persist.
        self.sync_loads.retain(|_, load| {
            let was_there = load.waiting.remove(&player) | load.reported.remove(&player);
            !was_there || !load.waiting.is_empty() || !load.reported.is_empty()
        });
        self.finish_loads(|load| load.waiting.is_empty());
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
            self.load_server_world(&world);
        }
    }

    pub(super) fn load_server_world(&mut self, world: &WorldResource) {
        if let Err(e) = self.load_resource(build_load_resource(world)) {
            error!("Could not load {}: {e}", world.url);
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
            } => self.load_server_world(&WorldResource {
                net_id,
                url,
                password,
                persistent,
                strategy,
            }),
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
                let world = WorldResource {
                    net_id,
                    url,
                    password,
                    persistent,
                    strategy: SYNCHRONIZED,
                };
                let delay = Duration::from_secs(u64::from(delay_seconds));
                self.delayed_worlds.push((Instant::now() + delay, world));
            }
            WorldCommand::Clear => {
                let worlds = self.resource_ids(|object| object.mode == 1);
                self.unload_all(&worlds);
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
                warn!("Ownership table is full ({most} objects); refusing new object {object}.");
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
            error!("NetID space exhausted; dropping request for {name}.");
            return Ok(());
        };
        if *own >= most {
            error!("{from} reached the per-player network-id limit ({most}); dropping {name}.");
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
        self.leave_sync_loads(player);
        if !uuid.is_empty() && self.session_of(uuid).is_none() {
            let own = self.resource_ids(|object| !object.persistent && object.creator == uuid);
            self.unload_all(&own);
        }
        let here = self.peers.values().filter(|peer| peer.authenticated);
        let Some(heir) = here.min_by_key(|peer| peer.admitted).map(|peer| peer.id) else {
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
        let temporary = self.resource_ids(|object| !object.persistent);
        self.unload_all(&temporary);
        info!("Database reset complete. Counter set to -1.");
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    fn world(id: &str, strategy: u8) -> Vec<u8> {
        build_load_resource(&WorldResource {
            net_id: id.into(),
            url: "u".into(),
            password: String::new(),
            persistent: false,
            strategy,
        })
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
            let stored = parse_resource_summary(&server.resources[id]).unwrap();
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
        let strategy = |p: &[u8]| parse_resource_summary(p).unwrap().strategy;
        assert_eq!(strategy(&server.resources_for_joiner(9)[0]), 2);
        assert!(server.sync_loads["a"].waiting.contains(&9));
        server.finish_sync_load("a");
        assert_eq!(strategy(&server.resources_for_joiner(10)[0]), 0);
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
        let stored = parse_resource_summary(&server.resources["w"]).unwrap();
        assert_eq!(stored.creator, "did:key:alice");
        assert_eq!((stored.url, stored.id), ("u".into(), "w".into()));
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
                let stored = parse_resource_summary(&server.resources[&id]).unwrap();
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
