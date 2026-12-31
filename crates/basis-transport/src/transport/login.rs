//! From the connection request to the arrival of a player: C# `BasisServerHandleEvents`
//! (`HandleConnectionRequest`, `OnNetworkAccepted`) and `BasisDIDAuthIdentity`.

use super::*;
use basis_config::RestrictionMode;
use basis_protocol::dotnet::sanitize_display_name;

pub(super) const HEADLESS_DISALLOWED: &str = "Headless client disallowed by server.";
const CAPABILITY_BATCHED_OWNERSHIP: u8 = 1;
/// In the size of the address in a connection request: a cookie follows it.
const HAS_COOKIE: u8 = 0x80;
/// C# `ServerReadyBatchMessage.MaxPayloadBytes`: a list of players is cut into messages of about this.
const READY_BATCH_BYTES: usize = 32 * 1024;
const OWNERSHIP_BATCH_BYTES: usize = 1100;

impl Server {
    pub(super) fn handle_connect_request(
        &mut self,
        data: &[u8],
        addr: SocketAddr,
        conn: u8,
    ) -> Result<(), String> {
        let mut r = Reader::new(data);
        let _property = r.get_u8()?;
        let protocol = r.get_i32()?;
        if protocol != PROTOCOL_ID {
            warn!("{addr} uses LiteNetLib protocol {protocol}, expected {PROTOCOL_ID}");
            self.send_raw(&[PROP_INVALID_PROTOCOL], addr);
            return Ok(());
        }
        let connect_time = r.get_i64()?;
        let remote_id = r.get_i32()?;
        let address_size = r.get_u8()?;
        r.get_bytes(usize::from(address_size & !HAS_COOKIE))?;
        let cookie = if address_size & HAS_COOKIE != 0 {
            r.get_bytes(connect_guard::COOKIE_BYTES)?
        } else {
            &[]
        };
        let mut r = Reader::new(r.get_bytes(r.remaining())?);

        if let Some(existing) = self.peers.get(&addr) {
            if existing.connect_time == connect_time {
                self.send_connect_accept(addr, connect_time, conn, existing.id);
                return Ok(());
            }
            // LiteNetLib: an older request is a stray, a newer one replaces the connection.
            if connect_time < existing.connect_time {
                return Ok(());
            }
            self.remove_peer(addr);
        } else {
            let closing = self.closing.get(&addr);
            if closing.is_some_and(|closing| connect_time < closing.connect_time) {
                return Ok(());
            }
            let now = Instant::now();
            let busy = self.has_many_logins();
            if self.connect_guard.needs_cookie(&self.config, busy, now)
                && !self.connect_guard.is_valid(cookie, addr, connect_time, now)
            {
                let cookie = self.connect_guard.cookie(addr, connect_time, now);
                let time = connect_time.to_le_bytes();
                let challenge = [&[PROP_CONNECT_COOKIE][..], &time, &cookie].concat();
                self.send_raw(&challenge, addr);
                return Ok(());
            }
            if !self.connect_guard.admit(addr.ip(), &self.config, now) {
                return Ok(());
            }
        }
        self.closing.remove(&addr);

        let version = self.check_request(&mut r, addr.ip());
        if let Err(refusal) = version {
            let mut w = Writer::new();
            let Refusal {
                kind,
                versions,
                reason,
            } = refusal;
            if kind == 0 {
                error!("connect.reject" => "Rejected for reason: {reason}");
            } else {
                error!("connect.rejectKind" => "Rejected (kind {kind}): {reason}");
                w.put_u32(0xBA51_5CE1);
                w.put_u8(kind);
                w.put_u16(versions.0);
                w.put_u16(versions.1);
            }
            w.put_string(&reason);
            self.send_disconnect_payload(addr, conn, connect_time, w.as_slice());
            return Ok(());
        }
        let identity = self.config.use_auth_identity;
        let login = Login::read(&mut r, identity);
        if let (false, Err(reason)) = (identity, &login) {
            error!("connect.reject" => "Rejected for reason: {reason}");
            self.send_disconnect(addr, conn, connect_time, reason);
            return Ok(());
        }

        let Some(id) = self.peer_ids.allocate(Instant::now()) else {
            return Ok(());
        };
        let mut peer = Peer::new(addr, id, connect_time, conn, &self.config);
        peer.version = version.unwrap_or_default();
        peer.remote_id = remote_id;
        peer.fragments.limit = megabytes(self.config.max_held_fragment_megabytes);
        self.peers.insert(addr, peer);
        self.visitors.fetch_add(1, Ordering::Relaxed);
        self.send_connect_accept(addr, connect_time, conn, id);
        let outcome = login.and_then(|login| self.begin_login(addr, login));
        if let Err(reason) = outcome {
            self.disconnect_peer(addr, reason);
        }
        Ok(())
    }

    /// Addresses with a login in progress, except this machine.
    fn pending_logins(&self) -> Vec<IpAddr> {
        let pending = self.peers.values().filter(|peer| !peer.authenticated);
        let addresses = pending.map(|peer| peer.endpoint.ip());
        addresses
            .filter(|ip| !ip.to_canonical().is_loopback())
            .collect()
    }

    /// Half of what is allowed: time to check who really is there.
    fn has_many_logins(&self) -> bool {
        let most = self.config.max_pending_logins;
        most > 0 && self.pending_logins().len() >= (most as usize / 2).max(1)
    }

    /// What C# decides before it accepts a connection.
    fn check_request(&self, r: &mut Reader<'_>, ip: IpAddr) -> Result<u16, Refusal> {
        let invalid = |_| Refusal::plain("Invalid client data.".into());
        if self.bans.is_ip_banned(ip) {
            return Err(Refusal::plain("Banned IP".into()));
        }
        let (count, limit) = (self.peers.len(), self.config.peer_limit);
        if count >= limit {
            return Err(Refusal::full(format!(
                "This server is full ({count}/{limit}). Please try again later."
            )));
        }
        let version = r.get_u16().map_err(invalid)?;
        if !(OLDEST_CLIENT_VERSION..=PROTOCOL_VERSION).contains(&version) {
            let guidance = if version < PROTOCOL_VERSION {
                "Update your Basis client to match the server."
            } else {
                "This server is running an older Basis build than your client."
            };
            return Err(Refusal {
                kind: 1,
                versions: (PROTOCOL_VERSION, version),
                reason: format!("This server needs client protocol v{PROTOCOL_VERSION}; your client is v{version}. {guidance}"),
            });
        }
        let (company, product) = read_application(r).map_err(invalid)?;
        let (own_company, own_product) = (&self.config.company_name, &self.config.product_name);
        if (own_company, own_product) != (&company, &product) {
            return Err(Refusal::plain(format!("This server only accepts company \"{own_company}\" and product \"{own_product}\"; your client reports company \"{company}\" and product \"{product}\".")));
        }
        let password = r.get_bytes_with_length();
        let expected = self.config.password.as_bytes();
        if self.config.use_auth {
            let password = password.map_err(|_| Refusal::plain("Malformed auth payload".into()))?;
            if !expected.is_empty() && password != expected {
                if password.is_empty() {
                    info!("User had an empty password, user is rejected");
                } else {
                    error!("Passwords do not match, user is rejected");
                }
                return Err(Refusal {
                    kind: 3,
                    versions: (0, 0),
                    reason: "Authentication failed, Auth rejected".into(),
                });
            }
        }
        if self.config.use_auth_identity && !self.may_start_login(ip) {
            return Err(Refusal::full(
                "This server is busy with other logins. Please try again in a moment.".into(),
            ));
        }
        Ok(version)
    }

    /// C# `BasisPendingLoginGate`: caps the logins in progress, in total and per address. IPv6
    /// counts per /64 network, and loopback is exempt.
    pub(super) fn may_start_login(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        if ip.is_loopback() {
            return true;
        }
        let pending = self.pending_logins();
        let network = connect_guard::network;
        let same = pending
            .iter()
            .filter(|other| network(**other) == network(ip));
        let below = |count: usize, limit: i32| limit <= 0 || count < limit as usize;
        below(pending.len(), self.config.max_pending_logins)
            && below(same.count(), self.config.max_pending_logins_per_address)
    }

    /// Takes in what the client says about itself. The error is the reason to disconnect it.
    fn begin_login(&mut self, addr: SocketAddr, login: Login) -> Result<(), &'static str> {
        if self.config.disallow_headless && login.metadata.is_headless() {
            return Err(HEADLESS_DISALLOWED);
        }
        let identity = self.config.use_auth_identity;
        let uuid = if !identity && login.metadata.is_anonymous() {
            format!("{:032x}", rand::random::<u128>())
        } else {
            login.metadata.uuid.clone()
        };
        if identity {
            if let Some(reason) = self.bans.reason(&uuid) {
                let reason = format!("Banned User!  Reason {reason}");
                self.disconnect_peer(addr, &reason);
                return Ok(());
            }
        }
        let peer = self.peers.get_mut(&addr).ok_or("")?;
        peer.did = uuid;
        peer.capabilities = login.capabilities;
        peer.avatar_change = login.avatar_change;
        peer.position = repack::decode_position(&login.pose.payload);
        peer.metadata = login.metadata;
        let id = peer.id;
        self.movements
            .insert(id, avatars::Movement::new(login.pose));
        if !identity {
            self.admit(addr);
            return Ok(());
        }
        let client_public = login.client_public.ok_or("Invalid connection key.")?;
        self.send_challenge(addr, client_public, &login.payload_hash)
    }

    fn send_challenge(
        &mut self,
        addr: SocketAddr,
        client_public: [u8; 32],
        payload_hash: &[u8; 32],
    ) -> Result<(), &'static str> {
        let (private, public) = basis_crypto::generate_keypair();
        let key = basis_crypto::derive_server_key(&private, &client_public, &public)
            .ok_or("Invalid connection key.")?;
        let nonce = basis_crypto::random_challenge();
        let server = &self.config.server_uuid;
        let challenge = build_challenge_v2(&nonce, &public, server);
        let peer = self.peers.get_mut(&addr).ok_or("")?;
        peer.inbound_cipher = Some(basis_crypto::PacketCipher::new(&key));
        peer.transcript = Some(basis_crypto::build_login_transcript(
            &peer.did,
            server,
            &nonce,
            &client_public,
            &public,
            payload_hash,
        ));
        if self.config.log_connection_handshake {
            info!("Processing connection from peer {}.", peer.id);
            info!("Sending out Writer with size : {}", challenge.len());
        }
        self.send_reliable(addr, AUTH_IDENTITY_CHANNEL, &challenge);
        Ok(())
    }

    pub(super) fn handle_auth_response(&mut self, addr: SocketAddr, payload: &[u8]) {
        let mut r = Reader::new(payload);
        let (signature, fragment) = match (r.get_bytes_with_length(), r.get_bytes_with_length()) {
            (Ok(signature), Ok(fragment)) => (signature, fragment),
            (signature, _) => {
                let part = if signature.is_ok() {
                    "fragment"
                } else {
                    "signature"
                };
                let reason = format!("Malformed auth response: bad {part} data");
                self.disconnect_peer(addr, &reason);
                return;
            }
        };
        let Some(peer) = self.peers.get(&addr).filter(|peer| !peer.authenticated) else {
            return;
        };
        // Naming one of several keys is not supported.
        let Some(transcript) = peer
            .transcript
            .as_deref()
            .filter(|_| matches!(fragment, b"" | b"N/A"))
        else {
            self.disconnect_peer(addr, "Authentication failed.");
            return;
        };
        let signed = Signature::from_slice(signature).is_ok_and(|signature| {
            did_to_verifying_key(&peer.did)
                .is_ok_and(|key| key.verify(transcript, &signature).is_ok())
        });
        if signed {
            self.admit(addr);
        } else {
            error!("Authentication failed for {}.", peer.did);
            self.disconnect_peer(addr, "was unable to authenticate!");
        }
    }

    /// Lets a player in whose identity is settled, unless the server is closed to them.
    pub(super) fn admit(&mut self, addr: SocketAddr) {
        let Some(peer) = self.peers.get(&addr).filter(|peer| !peer.authenticated) else {
            return;
        };
        let (id, uuid) = (peer.id, peer.did.clone());
        let verified = self.config.use_auth_identity;
        if verified {
            // C# `TryAdmit`: only sessions that proved the DID count, and the oldest makes room.
            let limit = self.config.how_many_duplicate_auth_can_exist;
            if limit == 0 {
                self.disconnect_peer(addr, "To Many Auths From this DID!");
                return;
            }
            let mut sessions: Vec<(u64, SocketAddr)> = self
                .peers
                .values()
                .filter(|peer| peer.authenticated && peer.did == uuid)
                .map(|peer| (peer.admitted, peer.endpoint))
                .collect();
            sessions.sort_unstable();
            let surplus = (sessions.len() + 1).saturating_sub(limit);
            for (_, old) in sessions.into_iter().take(surplus) {
                let old_id = self.peers[&old].id;
                info!("Peer {old_id} replaced by a newer login of {uuid} on peer {id}.");
                self.disconnect_peer(old, "Signed in again from another connection.");
            }
        }
        let closed = match self.config.restriction_mode {
            RestrictionMode::Normal => None,
            RestrictionMode::AllowList => (!self.allowlist.is_allowed(&uuid)
                && !self.is_staff(&uuid))
            .then_some("You are not on the allowlist."),
            RestrictionMode::BanList => self
                .ban_list
                .contains(&uuid)
                .then_some("You are not permitted on this server."),
            RestrictionMode::RejoinOnly => (!self
                .rejoin
                .as_ref()
                .is_some_and(|allowed| allowed.contains(&uuid))
                && !self.is_staff(&uuid))
            .then_some("The server is locked \u{2014} only players already here may rejoin."),
        };
        let name = sanitize_display_name(&self.peers[&addr].metadata.display_name);
        let closed = closed.or(name.is_empty().then_some("Choose a non-empty username."));
        if let Some(reason) = closed {
            info!("Rejecting peer {id} (UUID {uuid}): {reason}");
            self.disconnect_peer(addr, reason);
            return;
        }

        self.admissions += 1;
        let admitted = self.admissions;
        let Some(peer) = self.peers.get_mut(&addr) else {
            return;
        };
        peer.authenticated = true;
        peer.verified = verified;
        peer.admitted = admitted;
        peer.transcript = None;
        peer.metadata.uuid = uuid.clone();
        peer.metadata.display_name = name.clone();
        let platform = peer.metadata.platform.clone();
        let position = peer.position.unwrap_or_default();
        info!("Peer connected: {id}");
        self.content_keys.arrive(id);
        for movement in self.movements.values_mut() {
            movement.show_to_newcomer();
        }
        if let Ok(mut players) = self.control_players.lock() {
            players.push(basis_control::ControlPlayer {
                id,
                uuid: uuid.clone(),
                display_name: name.clone(),
            });
        }
        if let Ok(mut players) = self.health_players.lock() {
            let known = |text: String| if verified { text } else { String::new() };
            players.push(basis_health::PlayerSnapshot {
                net_id: id,
                uuid: known(uuid),
                display_name: known(name),
                platform: known(platform),
                position,
            });
        }
        self.welcome(addr);
    }

    /// Everything a player gets on arrival, and what the others learn about them.
    fn welcome(&mut self, addr: SocketAddr) {
        self.send_metadata(addr);
        let supply = build_registry_supply(&Self::plugin_messages());
        self.send_reliable(addr, REGISTRY_CONTROL_CHANNEL, &supply);
        if !self.net_ids.is_empty() {
            let mut w = Writer::new();
            w.put_u16(self.net_ids.len() as u16);
            for (name, id) in &self.net_ids {
                w.put_bytes(&build_net_id(name, *id));
            }
            self.send_reliable(addr, NET_ID_ASSIGNS_CHANNEL, w.as_slice());
        }
        self.announce_arrival(addr);
        let peer = &self.peers[&addr];
        let (id, batched) = (
            peer.id,
            peer.capabilities & CAPABILITY_BATCHED_OWNERSHIP != 0,
        );
        for (channel, message) in self.resources_for_joiner(id) {
            self.send_reliable(addr, channel, &message);
        }
        if let Some(library) = self.library_message() {
            self.send_reliable(addr, SERVER_LIBRARY_CHANNEL, &library);
        }
        let batch_bytes = if batched { OWNERSHIP_BATCH_BYTES } else { 1 };
        let mut batches = vec![Vec::new()];
        for (object, owner) in &self.ownership {
            if batches
                .last()
                .is_some_and(|batch| batch.len() >= batch_bytes)
            {
                batches.push(Vec::new());
            }
            if let Some(batch) = batches.last_mut() {
                batch.extend(build_ownership(*owner, object));
            }
        }
        for batch in batches.iter().filter(|batch| !batch.is_empty()) {
            self.send_reliable(addr, CHANGE_CURRENT_OWNER_CHANNEL, batch);
        }
        self.send_relay_state(addr);
        self.offer_all_images(id);
        self.send_admin_state(addr);
    }

    /// Introduces the new player and those who are here to each other.
    fn announce_arrival(&mut self, addr: SocketAddr) {
        let newcomer = &self.peers[&addr];
        let introduction = self.introduction(newcomer, newcomer.position);
        let batch = build_ready_batch(&[(newcomer.id, introduction)]);
        let viewer = newcomer.position;
        let mut lists: Vec<Vec<(u16, Vec<u8>)>> = vec![Vec::new()];
        let mut bytes = 0;
        for (id, other) in self.players() {
            if other == addr {
                continue;
            }
            let introduction = self.introduction(&self.peers[&other], viewer);
            if bytes >= READY_BATCH_BYTES {
                lists.push(Vec::new());
                bytes = 0;
            }
            bytes += introduction.len() + 2;
            if let Some(list) = lists.last_mut() {
                list.push((id, introduction));
            }
        }
        self.broadcast_except(addr, CREATE_REMOTE_PLAYERS_FOR_NEW_PEER_CHANNEL, &batch);
        for list in lists.iter().filter(|list| !list.is_empty()) {
            let batch = build_ready_batch(list);
            self.send_reliable(addr, CREATE_REMOTE_PLAYERS_FOR_NEW_PEER_CHANNEL, &batch);
        }
    }

    /// C# `ReadyMessage`: name, avatar and latest pose of a player, the pose in the quality the
    /// distance to `viewer` calls for.
    fn introduction(&self, peer: &Peer, viewer: Option<[f32; 3]>) -> Vec<u8> {
        let mut w = Writer::with_capacity(512);
        peer.metadata.write(&mut w);
        w.put_bytes(&peer.avatar_change);
        let meters = match (viewer, peer.position) {
            (Some(viewer), Some(position)) => distance(viewer, position),
            _ => 0.0,
        };
        let quality = if self.full_quality.contains(&peer.id) {
            AvatarQuality::High
        } else {
            self.quality_at(meters)
        };
        let (payload, additional) = match self.movements.get(&peer.id) {
            Some(movement) => movement.snapshot(quality, &self.config),
            None => (vec![0; quality.payload_size()], Vec::new()),
        };
        w.put_u8(quality as u8);
        w.put_bytes(&payload);
        if additional.is_empty() {
            w.put_u8(0);
        }
        w.put_bytes(&additional);
        w.into_vec()
    }

    pub(super) fn send_metadata(&mut self, addr: SocketAddr) {
        let Some(peer) = self.peers.get(&addr) else {
            return;
        };
        let rights = self.permissions.effective(&peer.did);
        let (permissions, extra_permissions) =
            permission_bitset::encode(&rights.allowed_rules(), &rights.denied_rules());
        let c = &self.config;
        let message = ServerMetadata {
            client: &peer.metadata,
            sync_interval: c.reduction_interval,
            base_multiplier: c.reduction_base,
            increase_rate: c.reduction_rate,
            slowest_send_rate: c.reduction_slowest,
            peer_limit: c.peer_limit as i32,
            permissions,
            extra_permissions,
            uplink_delta: c.uplink_delta,
            image_egress_mbps: c.image_egress_mbps,
            image_pickup_range: c.image_pickup_range_meters.max(0.0),
            server_uuid: &c.server_uuid,
        };
        let message = message.build();
        self.send_reliable(addr, METADATA_CHANNEL, &message);
    }
}

/// Why a connection request is turned down. Clients show the kinds above 0 in their own words.
struct Refusal {
    kind: u8,
    /// Of the server and the client.
    versions: (u16, u16),
    reason: String,
}

impl Refusal {
    fn plain(reason: String) -> Self {
        Self {
            kind: 0,
            versions: (0, 0),
            reason,
        }
    }

    fn full(reason: String) -> Self {
        Self {
            kind: 2,
            ..Self::plain(reason)
        }
    }
}
