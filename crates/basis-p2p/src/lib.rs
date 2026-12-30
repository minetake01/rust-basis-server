//! Port of C# `BasisServerP2PBroker`: players agree on a direct link through the server, which
//! introduces them to each other. Once both report the link up, the server stops relaying
//! between them.

use basis_wire::{Reader, WireResult, Writer};
use introduction::Meeting;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

pub mod introduction;

pub const P2P_CHANNEL: u8 = 54;
pub const SUB_REQUEST: u8 = 0;
pub const SUB_ACCEPT: u8 = 1;
pub const SUB_DECLINE: u8 = 2;
pub const SUB_CANCEL: u8 = 3;
pub const SUB_LINK_LOST: u8 = 4;
pub const SUB_SERVER_ARMED: u8 = 5;
pub const SUB_LINK_UP: u8 = 6;
pub const SUB_OFFLOADED: u8 = 7;

const MAX_TOKEN: usize = 64;
const MAX_SESSIONS_PER_PEER: usize = 4096;

/// C# `BasisP2PSignalMessage` behind its sub-type byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub sub: u8,
    pub other: u16,
    pub token: String,
    pub key: Option<[u8; 32]>,
}

impl Signal {
    pub fn parse(payload: &[u8]) -> WireResult<Self> {
        let mut r = Reader::new(payload);
        let sub = r.get_u8()?;
        let other = r.get_u16()?;
        let token = r.get_string_up_to(MAX_TOKEN)?;
        let key = match r.get_u8()? {
            1 => r.get_bytes(32).ok().and_then(|key| key.try_into().ok()),
            _ => None,
        };
        Ok(Self {
            sub,
            other,
            token,
            key,
        })
    }

    pub fn build(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.put_u8(self.sub);
        w.put_u16(self.other);
        w.put_string(&self.token);
        w.put_bool(self.key.is_some());
        w.put_bytes(self.key.as_ref().map_or(&[][..], |key| key));
        w.into_vec()
    }
}

struct Session {
    initiator: u16,
    target: u16,
    initiator_up: bool,
    target_up: bool,
    accepted: bool,
    meeting: Meeting,
}

impl Session {
    fn pair(&self) -> (u16, u16) {
        pair(self.initiator, self.target)
    }

    fn includes(&self, peer: u16) -> bool {
        peer == self.initiator || peer == self.target
    }
}

fn pair(a: u16, b: u16) -> (u16, u16) {
    (a.min(b), a.max(b))
}

/// `(recipient, message)`.
type Outbox = Vec<(u16, Signal)>;

fn signal(to: u16, sub: u8, token: &str, other: u16, key: Option<[u8; 32]>) -> (u16, Signal) {
    let token = token.to_string();
    let message = Signal {
        sub,
        other,
        token,
        key,
    };
    (to, message)
}

#[derive(Default)]
pub struct Broker {
    sessions: HashMap<String, Session>,
    peer_sessions: HashMap<u16, HashSet<String>>,
    offloaded: HashSet<(u16, u16)>,
}

impl Broker {
    pub fn is_offloaded(&self, a: u16, b: u16) -> bool {
        self.offloaded.contains(&pair(a, b))
    }

    /// Handles a message of player `from`. `may_request` is false while an admin has locked
    /// direct connections for them.
    pub fn handle(
        &mut self,
        from: u16,
        message: Signal,
        may_request: bool,
        is_here: impl Fn(u16) -> bool,
    ) -> Outbox {
        let mut out = match message.sub {
            SUB_REQUEST => self.request(from, message, may_request, &is_here),
            SUB_ACCEPT => self.accept(from, message, &is_here),
            SUB_DECLINE | SUB_CANCEL => {
                self.remove_session(&message.token);
                let Signal {
                    sub, other, token, ..
                } = message;
                vec![signal(other, sub, &token, from, None)]
            }
            SUB_LINK_LOST => self.link_lost(from, message),
            SUB_LINK_UP => self.link_up(from, &message.token),
            _ => Vec::new(),
        };
        out.retain(|(to, _)| is_here(*to));
        out
    }

    fn request(
        &mut self,
        from: u16,
        message: Signal,
        may_request: bool,
        is_here: &impl Fn(u16) -> bool,
    ) -> Outbox {
        let Signal {
            other, token, key, ..
        } = message;
        if token.is_empty() || (may_request && other == from) {
            return Vec::new();
        }
        let open = self.peer_sessions.get(&from);
        let full = open.is_some_and(|tokens| {
            tokens.len() >= MAX_SESSIONS_PER_PEER && !tokens.contains(&token)
        });
        if !may_request || !is_here(other) || full {
            return vec![signal(from, SUB_CANCEL, &token, other, None)];
        }
        let session = Session {
            initiator: from,
            target: other,
            initiator_up: false,
            target_up: false,
            accepted: false,
            meeting: Meeting::default(),
        };
        self.remove_session(&token);
        self.sessions.insert(token.clone(), session);
        for peer in [from, other] {
            let tokens = self.peer_sessions.entry(peer).or_default();
            tokens.insert(token.clone());
        }
        vec![
            signal(other, SUB_REQUEST, &token, from, key),
            signal(from, SUB_SERVER_ARMED, &token, other, None),
        ]
    }

    fn accept(&mut self, from: u16, message: Signal, is_here: &impl Fn(u16) -> bool) -> Outbox {
        let Signal {
            other, token, key, ..
        } = message;
        let session = self.sessions.get_mut(&token);
        let session = session.filter(|s| (s.target, s.initiator) == (from, other));
        let Some(session) = session else {
            return Vec::new();
        };
        session.accepted = true;
        if !is_here(other) {
            self.remove_session(&token);
        }
        vec![signal(other, SUB_ACCEPT, &token, from, key)]
    }

    fn link_up(&mut self, from: u16, token: &str) -> Outbox {
        let Some(session) = self.sessions.get_mut(token) else {
            return Vec::new();
        };
        if !session.includes(from) {
            return Vec::new();
        }
        if from == session.initiator {
            session.initiator_up = true;
        } else {
            session.target_up = true;
        }
        if !(session.initiator_up && session.target_up) {
            return Vec::new();
        }
        self.offloaded.insert(session.pair());
        let (initiator, target) = (session.initiator, session.target);
        vec![
            signal(initiator, SUB_OFFLOADED, token, target, None),
            signal(target, SUB_OFFLOADED, token, initiator, None),
        ]
    }

    fn link_lost(&mut self, from: u16, message: Signal) -> Outbox {
        if let Some(session) = self.sessions.get_mut(&message.token) {
            if !session.includes(from) {
                return Vec::new();
            }
            if session.initiator_up && session.target_up {
                self.offloaded.remove(&session.pair());
            }
            (session.initiator_up, session.target_up) = (false, false);
            session.accepted = true;
            session.meeting.reset();
        }
        let Signal { other, token, .. } = message;
        vec![signal(other, SUB_LINK_LOST, &token, from, None)]
    }

    /// A client behind `external` wants to be introduced to the other one of its session. Returns
    /// what to send where.
    pub fn introduce(
        &mut self,
        external: SocketAddr,
        message: &[u8],
        prediction: u8,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let Some((internal, token)) = introduction::parse_request(message) else {
            return Vec::new();
        };
        let session = self.sessions.get_mut(&token);
        let Some(session) = session.filter(|session| session.accepted) else {
            return Vec::new();
        };
        let meeting = &mut session.meeting;
        meeting.arrive(internal, external, &token, prediction)
    }

    /// Ends every session of a player who left and tells the players at the other end.
    pub fn remove_peer(&mut self, peer: u16) -> Outbox {
        let tokens = self.peer_sessions.remove(&peer).unwrap_or_default();
        let mut out = Vec::new();
        for token in tokens {
            if let Some(session) = self.remove_session(&token) {
                let other = if session.initiator == peer {
                    session.target
                } else {
                    session.initiator
                };
                out.push(signal(other, SUB_CANCEL, &token, peer, None));
            }
        }
        out
    }

    fn remove_session(&mut self, token: &str) -> Option<Session> {
        let session = self.sessions.remove(token)?;
        for peer in [session.initiator, session.target] {
            if let Some(tokens) = self.peer_sessions.get_mut(&peer) {
                tokens.remove(token);
            }
        }
        if session.initiator_up && session.target_up {
            self.offloaded.remove(&session.pair());
        }
        Some(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: Option<[u8; 32]> = Some([7; 32]);

    fn say(broker: &mut Broker, from: u16, sub: u8, other: u16, token: &str) -> Outbox {
        let (_, message) = signal(0, sub, token, other, KEY);
        broker.handle(from, message, true, |id| id < 10)
    }

    /// `(recipient, sub-type, other player)` of each message.
    fn told(out: Outbox) -> Vec<(u16, u8, u16)> {
        out.iter().map(|(to, m)| (*to, m.sub, m.other)).collect()
    }

    #[test]
    fn a_pair_is_offloaded_only_while_both_links_are_up() {
        let mut broker = Broker::default();
        let out = say(&mut broker, 1, SUB_REQUEST, 2, "t");
        assert_eq!((out[0].1.key, out[1].1.key), (KEY, None));
        assert_eq!(told(out), [(2, SUB_REQUEST, 1), (1, SUB_SERVER_ARMED, 2)]);
        let accepted = say(&mut broker, 2, SUB_ACCEPT, 1, "t");
        assert_eq!(told(accepted), [(1, SUB_ACCEPT, 2)]);
        assert!(say(&mut broker, 1, SUB_LINK_UP, 2, "t").is_empty());
        assert!(!broker.is_offloaded(1, 2));
        let up = say(&mut broker, 2, SUB_LINK_UP, 1, "t");
        assert_eq!(told(up), [(1, SUB_OFFLOADED, 2), (2, SUB_OFFLOADED, 1)]);
        assert!(broker.is_offloaded(2, 1));
        assert!(say(&mut broker, 3, SUB_LINK_LOST, 1, "t").is_empty());
        assert!(broker.is_offloaded(1, 2));
        let lost = say(&mut broker, 1, SUB_LINK_LOST, 2, "t");
        assert_eq!(told(lost), [(2, SUB_LINK_LOST, 1)]);
        assert!(!broker.is_offloaded(1, 2));
        assert_eq!(told(broker.remove_peer(1)), [(2, SUB_CANCEL, 1)]);
        assert!(broker.sessions.is_empty());
    }

    #[test]
    fn requests_that_cannot_work_are_cancelled_or_ignored() {
        let mut broker = Broker::default();
        assert!(say(&mut broker, 1, SUB_REQUEST, 1, "t").is_empty());
        assert!(say(&mut broker, 1, SUB_REQUEST, 2, "").is_empty());
        let absent = say(&mut broker, 1, SUB_REQUEST, 50, "t");
        assert_eq!(told(absent), [(1, SUB_CANCEL, 50)]);
        let (_, message) = signal(0, SUB_REQUEST, "t", 2, None);
        let locked = broker.handle(1, message, false, |_| true);
        assert_eq!(told(locked), [(1, SUB_CANCEL, 2)]);
        assert!(say(&mut broker, 2, SUB_ACCEPT, 1, "t").is_empty());
        assert!(broker.sessions.is_empty());
    }

    #[test]
    fn signals_survive_the_wire_and_long_tokens_read_as_empty() {
        let (_, message) = signal(0, SUB_REQUEST, "abc", 513, KEY);
        let bytes = message.build();
        assert_eq!(bytes[..9], [0, 1, 2, 4, 0, b'a', b'b', b'c', 1]);
        assert_eq!(Signal::parse(&bytes), Ok(message));
        let (_, long) = signal(0, SUB_REQUEST, &"x".repeat(65), 1, None);
        assert_eq!(Signal::parse(&long.build()).unwrap().token, "");
    }
}
