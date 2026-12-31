//! Requests to the storage of worlds and props: a port of C# `BasisServerStorage`.

pub(super) mod store;

use super::*;
use basis_files::program_folder;
use store::{Limits, Request, Status};

const MAX_IN_FLIGHT: usize = 16;
const FOLDER: &str = "storage";

/// `None` if the storage is off or cannot be opened.
pub(super) fn open(c: &ServerConfig) -> Option<Storage> {
    if !c.storage_enabled {
        info!("Player storage is off (StorageEnabled is false).");
        return None;
    }
    let name = c.storage_backend.trim();
    let is_file = name.is_empty() || name.eq_ignore_ascii_case("file");
    let name = if is_file && !c.has_file_support {
        "memory"
    } else {
        name
    };
    let storage = Storage::open(name, &program_folder().join(FOLDER));
    if let Err(e) = &storage {
        error!("Player storage could not start the '{name}' backend, so it is off: {e}");
    }
    if !c.use_auth_identity {
        warn!("Player storage only serves verified identities, and UseAuthIdentity is off, so every storage request will be refused.");
    }
    storage.ok()
}

/// `value`, or what C# uses if it is not positive.
fn or(value: i32, default: u32) -> u32 {
    match value {
        1.. => value.unsigned_abs(),
        _ => default,
    }
}

impl Server {
    fn storage_limits(&self) -> Limits {
        let c = &self.config;
        let window = or(c.storage_new_window_minutes, 60);
        Limits {
            bytes_per_player: or(c.storage_bytes_per_player, 16384).min(1024 * 1024) as usize,
            total_bytes: i64::from(or(c.storage_total_megabytes, 256)) * 1024 * 1024,
            new_per_address: or(c.storage_new_per_address, 4),
            new_window: Duration::from_secs(u64::from(window) * 60),
            new_per_hour: or(c.storage_new_per_hour, 60),
        }
    }

    pub(super) fn handle_storage(&mut self, from: u16, payload: &[u8]) {
        let Some(request) = Request::read(payload) else {
            return;
        };
        let (op, id) = (request.op, request.id);
        let limits = self.storage_limits();
        let permitted = self.may(from, nodes::USE_STORAGE) || request.body.is_none();
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        let refused = match &mut self.storage {
            None => Some(Status::Unavailable),
            Some(_) if !peer.verified || !permitted => Some(Status::Denied),
            Some(_) if peer.storing >= MAX_IN_FLIGHT => Some(Status::Busy),
            Some(storage) => {
                let (ticket, address) = (peer.admitted, self.net.address(from).ip());
                let queued = storage.submit(ticket, address, &peer.did, request, limits);
                peer.storing += usize::from(queued.is_ok());
                queued.err()
            }
        };
        if let Some(status) = refused {
            let limit = match self.storage {
                Some(_) => limits.bytes_per_player,
                None => 0,
            };
            self.answer_storage(from, &store::refusal(op, id, status, limit));
        }
    }

    /// Who gives the number 0 wants no answer.
    fn answer_storage(&mut self, to: u16, reply: &[u8]) {
        if reply[1..3] != [0, 0] {
            self.send_reliable(to, STORAGE_CHANNEL, reply);
        }
    }

    pub(super) fn update_storage(&mut self, now: Instant) {
        let days = self.config.storage_expiry_days;
        let Some(storage) = &mut self.storage else {
            return;
        };
        storage.expire(days, now);
        let replies: Vec<_> = std::iter::from_fn(|| storage.next_reply()).collect();
        for (admitted, reply) in replies {
            let mut peers = self.peers.values_mut();
            if let Some(peer) = peers.find(|peer| peer.authenticated && peer.admitted == admitted) {
                peer.storing -= 1;
                let id = peer.id;
                self.answer_storage(id, &reply);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::net::transport::moved;

    const GET: [u8; 9] = [0, 7, 0, 1, 0, b's', 1, 0, b'k'];

    /// The status in the answer to a question for one value.
    fn ask(server: &mut Server, from: u16) -> u8 {
        drain_outbox(server);
        server.handle_storage(from, &GET);
        let started = Instant::now();
        loop {
            server.update_storage(Instant::now());
            if let Some(reply) = sent_on(server, from, STORAGE_CHANNEL).pop() {
                assert_eq!(reply[..3], GET[..3]);
                return reply[3];
            }
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn only_proven_players_with_the_permission_are_served() {
        let (mut server, _, alice, bob) = server_with_players();
        assert_eq!(ask(&mut server, alice), Status::NotFound as u8);
        assert_eq!(server.peers[&alice].storing, 0);
        server.peers.get_mut(&bob).unwrap().verified = false;
        assert_eq!(ask(&mut server, bob), Status::Denied as u8);
        server
            .permissions
            .set_group_node("default", nodes::USE_STORAGE, false);
        assert_eq!(ask(&mut server, alice), Status::Denied as u8);
        server.storage = None;
        assert_eq!(ask(&mut server, alice), Status::Unavailable as u8);
    }

    #[test]
    fn answers_follow_a_player_to_a_new_address() {
        let (mut server, _, alice, _) = server_with_players();
        server.handle_storage(alice, &GET);
        let elsewhere: SocketAddr = "192.0.2.7:9".parse().unwrap();
        server.handle_datagram(&moved(0, 0, 2), elsewhere).unwrap();
        assert_eq!(server.net.address(alice), elsewhere);
        let started = Instant::now();
        while server.peers[&alice].storing > 0 {
            assert!(started.elapsed() < Duration::from_secs(10));
            server.update_storage(Instant::now());
        }
        assert_eq!(
            sent_on(&server, 9u16.wrapping_sub(5000), STORAGE_CHANNEL).len(),
            1
        );
    }

    #[test]
    fn a_player_has_few_requests_open_at_once() {
        let (mut server, _, alice, _) = server_with_players();
        drain_outbox(&server);
        for _ in 0..=MAX_IN_FLIGHT {
            server.handle_storage(alice, &GET);
        }
        let refused = sent_on(&server, alice, STORAGE_CHANNEL);
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0][3], Status::Busy as u8);
    }
}
