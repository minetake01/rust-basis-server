//! From the connection request to the arrival of a player: C# `BasisServerHandleEvents`
//! (`HandleConnectionRequest`, `OnNetworkAccepted`) and `BasisDIDAuthIdentity`.

use super::*;
use crate::net::connect_guard::network;
use crate::net::transport::{Request, Screening};
use basis_config::RestrictionMode;
use basis_protocol::dotnet::sanitize_display_name;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

pub(super) const HEADLESS_DISALLOWED: &str = "Headless client disallowed by server.";
/// C# `ServerReadyBatchMessage.MaxPayloadBytes`: a list of players is cut into messages of about this.
const READY_BATCH_BYTES: usize = 32 * 1024;
const OWNERSHIP_BATCH_BYTES: usize = 1100;

impl Server {
    pub(super) fn handle_request(&mut self, request: &Request<'_>) -> Result<(), String> {
        let busy = self.has_many_logins();
        match self.net.screen(request, busy, &self.config) {
            Screening::Ignore => return Ok(()),
            Screening::Consider => {}
            Screening::Replace(former) => self.remove_peer(former),
        }
        let mut r = Reader::new(request.data);
        let version = match self.check_request(&mut r, request.address.ip()) {
            Ok(version) => version,
            Err(refusal) => {
                self.net.refuse(request, &refusal.build(), &self.config);
                return Ok(());
            }
        };
        let identity = self.config.use_auth_identity;
        let login = Login::read(&mut r, identity);
        if let (false, Err(reason)) = (identity, &login) {
            error!("connect.reject" => "Rejected for reason: {reason}");
            self.net.refuse(request, &peers::text(reason), &self.config);
            return Ok(());
        }
        let Some(id) = self.net.accept(request, &self.config) else {
            return Ok(());
        };
        let mut peer = Peer::new(id);
        peer.version = version;
        self.peers.insert(id, peer);
        let outcome = login.and_then(|login| self.begin_login(id, login));
        if let Err(reason) = outcome {
            self.disconnect_peer(id, reason);
        }
        Ok(())
    }

    /// Addresses with a login in progress, except this machine.
    fn pending_logins(&self) -> Vec<IpAddr> {
        let pending = self.peers.values().filter(|peer| !peer.authenticated);
        let addresses = pending.map(|peer| self.net.address(peer.id).ip());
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
        if self.access.bans.is_ip_banned(ip) {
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
        let same = pending
            .iter()
            .filter(|other| network(**other) == network(ip));
        let below = |count: usize, limit: i32| limit <= 0 || count < limit as usize;
        below(pending.len(), self.config.max_pending_logins)
            && below(same.count(), self.config.max_pending_logins_per_address)
    }

    /// Takes in what the client says about itself. The error is the reason to disconnect it.
    fn begin_login(&mut self, id: u16, login: Login) -> Result<(), &'static str> {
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
            if let Some(reason) = self.access.bans.reason(&uuid) {
                let reason = format!("Banned User!  Reason {reason}");
                self.disconnect_peer(id, &reason);
                return Ok(());
            }
        }
        let peer = self.peers.get_mut(&id).ok_or("")?;
        peer.did = uuid;
        peer.capabilities = login.capabilities;
        peer.avatar_change = login.avatar_change;
        peer.position = repack::decode_position(&login.pose.payload);
        peer.metadata = login.metadata;
        self.avatars
            .movements
            .insert(id, avatars::Movement::new(login.pose));
        if !identity {
            self.admit(id);
            return Ok(());
        }
        let client_public = login.client_public.ok_or("Invalid connection key.")?;
        self.send_challenge(id, client_public, &login.payload_hash)
    }

    fn send_challenge(
        &mut self,
        id: u16,
        client_public: [u8; 32],
        payload_hash: &[u8; 32],
    ) -> Result<(), &'static str> {
        let (private, public) = basis_crypto::generate_keypair();
        let key = basis_crypto::derive_server_key(&private, &client_public, &public)
            .ok_or("Invalid connection key.")?;
        let nonce = basis_crypto::random_challenge();
        let server = &self.config.server_uuid;
        let challenge = build_challenge_v2(&nonce, &public, server);
        let peer = self.peers.get_mut(&id).ok_or("")?;
        peer.transcript = Some(basis_crypto::build_login_transcript(
            &peer.did,
            server,
            &nonce,
            &client_public,
            &public,
            payload_hash,
        ));
        self.net.expect_sealed(id, &key);
        if self.config.log_connection_handshake {
            info!("Processing connection from peer {id}.");
            info!("Sending out Writer with size : {}", challenge.len());
        }
        self.send_reliable(id, AUTH_IDENTITY_CHANNEL, &challenge);
        Ok(())
    }

    pub(super) fn handle_auth_response(&mut self, id: u16, payload: &[u8]) {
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
                self.disconnect_peer(id, &reason);
                return;
            }
        };
        let Some(peer) = self.peers.get(&id).filter(|peer| !peer.authenticated) else {
            return;
        };
        // Naming one of several keys is not supported.
        let Some(transcript) = peer
            .transcript
            .as_deref()
            .filter(|_| matches!(fragment, b"" | b"N/A"))
        else {
            self.disconnect_peer(id, "Authentication failed.");
            return;
        };
        let signed = Signature::from_slice(signature).is_ok_and(|signature| {
            did_to_verifying_key(&peer.did)
                .is_ok_and(|key| key.verify(transcript, &signature).is_ok())
        });
        if signed {
            self.admit(id);
        } else {
            error!("Authentication failed for {}.", peer.did);
            self.disconnect_peer(id, "was unable to authenticate!");
        }
    }

    /// Lets a player in whose identity is settled, unless the server is closed to them.
    pub(super) fn admit(&mut self, id: u16) {
        let Some(peer) = self.peers.get(&id).filter(|peer| !peer.authenticated) else {
            return;
        };
        let uuid = peer.did.clone();
        let verified = self.config.use_auth_identity;
        if verified {
            // C# `TryAdmit`: only sessions that proved the DID count, and the oldest makes room.
            let limit = self.config.how_many_duplicate_auth_can_exist;
            if limit == 0 {
                self.disconnect_peer(id, "To Many Auths From this DID!");
                return;
            }
            let mut sessions: Vec<(u64, u16)> = self
                .peers
                .values()
                .filter(|peer| peer.authenticated && peer.did == uuid)
                .map(|peer| (peer.admitted, peer.id))
                .collect();
            sessions.sort_unstable();
            let surplus = (sessions.len() + 1).saturating_sub(limit);
            for (_, old) in sessions.into_iter().take(surplus) {
                info!("Peer {old} replaced by a newer login of {uuid} on peer {id}.");
                self.disconnect_peer(old, "Signed in again from another connection.");
            }
        }
        let closed = match self.config.restriction_mode {
            RestrictionMode::Normal => None,
            RestrictionMode::AllowList => (!self.access.allowlist.is_allowed(&uuid)
                && !self.is_staff(&uuid))
            .then_some("You are not on the allowlist."),
            RestrictionMode::BanList => self
                .access
                .ban_list
                .contains(&uuid)
                .then_some("You are not permitted on this server."),
            RestrictionMode::RejoinOnly => (!self
                .access
                .rejoin
                .as_ref()
                .is_some_and(|allowed| allowed.contains(&uuid))
                && !self.is_staff(&uuid))
            .then_some("The server is locked \u{2014} only players already here may rejoin."),
        };
        let name = sanitize_display_name(&self.peers[&id].metadata.display_name);
        let closed = closed.or(name.is_empty().then_some("Choose a non-empty username."));
        if let Some(reason) = closed {
            info!("Rejecting peer {id} (UUID {uuid}): {reason}");
            self.disconnect_peer(id, reason);
            return;
        }

        self.admissions += 1;
        let admitted = self.admissions;
        let Some(peer) = self.peers.get_mut(&id) else {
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
        self.keys.ledger.arrive(id);
        self.avatars.forget(id);
        self.status.players().push(basis_status::Player {
            id,
            uuid,
            display_name: name,
            platform,
            verified,
            position,
        });
        self.welcome(id);
    }

    /// Everything a player gets on arrival, and what the others learn about them.
    fn welcome(&mut self, id: u16) {
        self.send_metadata(id);
        let supply = build_registry_supply(&Self::plugin_messages());
        self.send_reliable(id, REGISTRY_CONTROL_CHANNEL, &supply);
        if !self.net_ids.is_empty() {
            let mut w = Writer::new();
            w.put_u16(self.net_ids.len() as u16);
            for (name, id) in &self.net_ids {
                w.put_bytes(&build_net_id(name, *id));
            }
            self.send_reliable(id, NET_ID_ASSIGNS_CHANNEL, w.as_slice());
        }
        self.announce_arrival(id);
        let peer = &self.peers[&id];
        let batched = peer.capabilities & capability::BATCHED_OWNERSHIP != 0;
        for (channel, message) in self.resources_for_joiner(id) {
            self.send_reliable(id, channel, &message);
        }
        if let Some(library) = self.library_message() {
            self.send_reliable(id, SERVER_LIBRARY_CHANNEL, &library);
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
            self.send_reliable(id, CHANGE_CURRENT_OWNER_CHANNEL, batch);
        }
        self.send_cameras(id);
        self.send_spheres(id);
        self.offer_all_images(id);
        self.send_admin_state(id);
    }

    /// Introduces the new player and those who are here to each other.
    fn announce_arrival(&mut self, id: u16) {
        let newcomer = &self.peers[&id];
        let introduction = self.introduction(newcomer, newcomer.position);
        let viewer = newcomer.position;
        let mut lists: Vec<Vec<(u16, Vec<u8>)>> = vec![Vec::new()];
        let mut bytes = 0;
        for other in self.players() {
            if other == id {
                continue;
            }
            let introduction = self.introduction(&self.peers[&other], viewer);
            if bytes >= READY_BATCH_BYTES {
                lists.push(Vec::new());
                bytes = 0;
            }
            bytes += introduction.len() + 2;
            if let Some(list) = lists.last_mut() {
                list.push((other, introduction));
            }
        }
        self.arrivals.push((newcomer.admitted, id, introduction));
        // To compress them is most of the work when a crowd comes in.
        let lists = lists.par_iter().filter(|list| !list.is_empty());
        let batches: Vec<Vec<u8>> = lists.map(|list| build_ready_batch(list)).collect();
        for batch in batches {
            self.send_reliable(id, CREATE_REMOTE_PLAYERS_FOR_NEW_PEER_CHANNEL, &batch);
        }
    }

    /// C# `JoinBroadcast`: tells everybody who has come in lately. One message for all of them, as
    /// otherwise a crowd that comes in at once costs a message for each pair of players.
    pub(super) fn announce_arrivals(&mut self) {
        let arrivals = std::mem::take(&mut self.arrivals);
        let mut rest = &arrivals[..];
        while let Some((first, _, _)) = rest.first() {
            let mut bytes = 0;
            let fits = |(_, _, introduction): &&(u64, u16, Vec<u8>)| {
                bytes += introduction.len() + 2;
                bytes <= READY_BATCH_BYTES
            };
            let count = rest.iter().take_while(fits).count().max(1);
            let batch = &rest[..count];
            let records = |from: usize| {
                let records = batch[from..].iter();
                let records = records.map(|(_, id, introduction)| (*id, introduction.clone()));
                build_ready_batch(&records.collect::<Vec<_>>())
            };
            let everybody = records(0);
            for id in self.players() {
                // Who came before is on the list they got on arrival.
                let admitted = self.peers[&id].admitted;
                if admitted < *first {
                    self.send_reliable(id, CREATE_REMOTE_PLAYERS_FOR_NEW_PEER_CHANNEL, &everybody);
                    continue;
                }
                let later = batch.partition_point(|(other, _, _)| *other <= admitted);
                if later < count {
                    let news = records(later);
                    self.send_reliable(id, CREATE_REMOTE_PLAYERS_FOR_NEW_PEER_CHANNEL, &news);
                }
            }
            rest = &rest[count..];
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
            avatars::quality_at(meters, &self.config)
        };
        let (payload, additional) = match self.avatars.movements.get(&peer.id) {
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

    pub(super) fn send_metadata(&mut self, id: u16) {
        let Some(peer) = self.peers.get(&id) else {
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
        self.send_reliable(id, METADATA_CHANNEL, &message);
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

    /// Writes it to the log, and as the client gets it.
    fn build(&self) -> Vec<u8> {
        let (kind, reason) = (self.kind, &self.reason);
        let mut w = Writer::new();
        if kind == 0 {
            error!("connect.reject" => "Rejected for reason: {reason}");
        } else {
            error!("connect.rejectKind" => "Rejected (kind {kind}): {reason}");
            w.put_u32(0xBA51_5CE1);
            w.put_u8(kind);
            w.put_u16(self.versions.0);
            w.put_u16(self.versions.1);
        }
        w.put_string(reason);
        w.into_vec()
    }

    fn full(reason: String) -> Self {
        Self {
            kind: 2,
            ..Self::plain(reason)
        }
    }
}
