//! Introducing two players to each other through their routers: the messages of LiteNetLib's
//! `NatPunchModule` and the introduction half of C# `BasisServerP2PBroker`.

use basis_wire::{Reader, WireResult, Writer};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

const MAX_TOKEN: usize = 256;
const REQUEST: &str = "LiteNetLib.NatPunchModule+NatIntroduceRequestPacket";
const RESPONSE: &str = "LiteNetLib.NatPunchModule+NatIntroduceResponsePacket";

/// LiteNetLib tells its messages apart by a hash of their class name.
fn type_id(name: &str) -> u64 {
    let step = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(1_099_511_628_211);
    name.bytes().fold(14_695_981_039_346_656_037, step)
}

fn read_address(r: &mut Reader<'_>) -> WireResult<SocketAddr> {
    let ip = if r.get_u8()? == 0 {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(r.get_bytes(4)?);
        IpAddr::from(bytes)
    } else {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(r.get_bytes(16)?);
        IpAddr::from(bytes)
    };
    Ok(SocketAddr::new(ip, r.get_u16()?))
}

fn put_address(w: &mut Writer, address: SocketAddr) {
    match address.ip() {
        IpAddr::V4(ip) => {
            w.put_u8(0);
            w.put_bytes(&ip.octets());
        }
        IpAddr::V6(ip) => {
            w.put_u8(1);
            w.put_bytes(&ip.octets());
        }
    }
    w.put_u16(address.port());
}

/// A client that wants to be introduced: its own address, and the session.
pub fn parse_request(message: &[u8]) -> Option<(SocketAddr, String)> {
    let mut r = Reader::new(message);
    if r.get_u64().ok()? != type_id(REQUEST) {
        return None;
    }
    let internal = read_address(&mut r).ok()?;
    Some((internal, r.get_string_up_to(MAX_TOKEN).ok()?))
}

/// Tells a client where the other one is. `predicted` further ports are tried, for routers that
/// use a new one for every destination.
fn build(internal: SocketAddr, external: SocketAddr, token: &str, predicted: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.put_u64(type_id(RESPONSE));
    put_address(&mut w, internal);
    put_address(&mut w, external);
    w.put_string(token);
    w.put_u8(predicted);
    w.into_vec()
}

/// Where a client is on its own network, and as seen from here.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Client {
    internal: SocketAddr,
    external: SocketAddr,
}

impl Client {
    /// A repeated request; the router may have picked another port in the meantime.
    fn is(&self, other: &Self) -> bool {
        self.external == other.external
            || self.internal == other.internal && self.external.ip() == other.external.ip()
    }
}

/// The clients of one session that asked to be introduced.
#[derive(Default)]
pub(crate) struct Meeting {
    clients: Vec<Client>,
    introduced: bool,
}

impl Meeting {
    /// `(receiver, message)` for both, once both are known.
    pub(crate) fn arrive(
        &mut self,
        internal: SocketAddr,
        external: SocketAddr,
        token: &str,
        prediction: u8,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let client = Client { internal, external };
        match self.clients.iter().position(|known| known.is(&client)) {
            Some(index) => self.clients[index] = client,
            None if self.clients.len() < 2 => self.clients.push(client),
            None => return Vec::new(),
        }
        let &[mut a, mut b] = &self.clients[..] else {
            return Vec::new();
        };
        let same_network = a.external.ip() == b.external.ip();
        let first = !std::mem::replace(&mut self.introduced, true);
        let predicted = if first && !same_network {
            prediction
        } else {
            0
        };
        if same_network && a.internal.ip() == b.internal.ip() {
            // On one machine only the loopback address is sure to work.
            a.internal.set_ip(Ipv4Addr::LOCALHOST.into());
            b.internal.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        let about = |other: Client| build(other.internal, other.external, token, predicted);
        vec![(b.external, about(a)), (a.external, about(b))]
    }

    /// The link broke; both ask again.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn requests_are_told_from_other_messages() {
        let mut w = Writer::new();
        w.put_u64(type_id(REQUEST));
        put_address(&mut w, addr("[2001:db8::1]:7"));
        w.put_string("token");
        let whole = w.into_vec();
        let expected = (addr("[2001:db8::1]:7"), "token".to_string());
        assert_eq!(parse_request(&whole), Some(expected));
        for length in 0..whole.len() {
            assert_eq!(parse_request(&whole[..length]), None, "{length}");
        }
        let answer = build(addr("1.2.3.4:5"), addr("1.2.3.4:5"), "t", 0);
        assert_eq!(parse_request(&answer), None);
    }

    #[test]
    fn both_learn_of_each_other_once_both_are_there() {
        let mut meeting = Meeting::default();
        let (a_in, a_out) = (addr("192.168.0.2:10"), addr("1.1.1.1:100"));
        let (b_in, b_out) = (addr("192.168.0.2:20"), addr("2.2.2.2:200"));
        let mut arrive = |internal, external| meeting.arrive(internal, external, "t", 32);
        assert!(arrive(a_in, a_out).is_empty());
        let moved = addr("1.1.1.1:101");
        assert!(arrive(a_in, moved).is_empty(), "the same one again");
        let told = arrive(b_in, b_out);
        let expected = [
            (b_out, build(a_in, moved, "t", 32)),
            (moved, build(b_in, b_out, "t", 32)),
        ];
        assert_eq!(told, expected);
        assert_eq!(arrive(b_in, b_out)[0].1, build(a_in, moved, "t", 0));
        assert!(arrive(b_in, addr("3.3.3.3:1")).is_empty(), "a third one");
    }

    #[test]
    fn two_on_one_machine_meet_on_loopback() {
        let mut meeting = Meeting::default();
        let (a_in, b_in) = (addr("192.168.0.2:10"), addr("192.168.0.2:20"));
        let (a_out, b_out) = (addr("1.1.1.1:100"), addr("1.1.1.1:200"));
        meeting.arrive(a_in, a_out, "t", 32);
        let told = meeting.arrive(b_in, b_out, "t", 32);
        assert_eq!(told[0].1, build(addr("127.0.0.1:10"), a_out, "t", 0));
    }
}
