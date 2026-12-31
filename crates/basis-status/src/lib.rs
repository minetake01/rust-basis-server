//! What the health endpoint, the REST API and basisctl see of the running server, and what they ask
//! of it. The server keeps this up to date and carries out the requests.

use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Mutex, MutexGuard};

/// Packets and bytes since the start.
#[derive(Default)]
pub struct Counters {
    pub rx_packets: AtomicU64,
    pub tx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub tx_bytes: AtomicU64,
    /// Packets the operating system refused since the last telemetry report.
    pub send_failures: AtomicU64,
}

#[derive(Clone, Debug, Default)]
pub struct Player {
    pub id: u16,
    pub uuid: String,
    pub display_name: String,
    pub platform: String,
    /// Otherwise the texts are only what the client claims.
    pub verified: bool,
    pub position: [f32; 3],
}

#[derive(Clone, Debug, Default)]
pub struct World {
    pub id: String,
    pub url: String,
    pub persistent: bool,
    pub admin_locked: bool,
    pub strategy: u8,
}

/// Something the server is asked to do.
#[derive(Clone, Debug)]
pub enum Request {
    LoadWorld {
        id: String,
        url: String,
        password: String,
        persistent: bool,
        strategy: u8,
    },
    UnloadWorld {
        id: String,
    },
    ClearWorlds,
    SwitchWorld {
        id: String,
        url: String,
        password: String,
        persistent: bool,
        announce: String,
        delay_seconds: u32,
    },
    /// To one player, named by UUID, or to everybody.
    Announce {
        target: Option<String>,
        message: String,
    },
}

pub struct Status {
    pub started: DateTime<Utc>,
    pub counters: Counters,
    /// Connections, whether logged in or not.
    pub visitors: AtomicUsize,
    /// This and the name change while the server runs.
    pub peer_limit: AtomicUsize,
    name: Mutex<String>,
    players: Mutex<Vec<Player>>,
    worlds: Mutex<Vec<World>>,
    requests: Mutex<Vec<Request>>,
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl Status {
    pub fn new(name: &str, peer_limit: usize) -> Self {
        Self {
            started: Utc::now(),
            counters: Counters::default(),
            visitors: AtomicUsize::new(0),
            peer_limit: AtomicUsize::new(peer_limit),
            name: Mutex::new(name.into()),
            players: Mutex::default(),
            worlds: Mutex::default(),
            requests: Mutex::default(),
        }
    }

    pub fn name(&self) -> MutexGuard<'_, String> {
        lock(&self.name)
    }

    /// Everybody who has been let in, in the order of their arrival.
    pub fn players(&self) -> MutexGuard<'_, Vec<Player>> {
        lock(&self.players)
    }

    pub fn update_player(&self, id: u16, change: impl FnOnce(&mut Player)) {
        if let Some(player) = self.players().iter_mut().find(|player| player.id == id) {
            change(player);
        }
    }

    pub fn worlds(&self) -> MutexGuard<'_, Vec<World>> {
        lock(&self.worlds)
    }

    pub fn ask(&self, request: Request) {
        lock(&self.requests).push(request);
    }

    /// What was asked for since the last call.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut *lock(&self.requests))
    }
}
