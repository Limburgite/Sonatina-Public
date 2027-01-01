//! Finding each other in the network at hand.
//!
//! While the page for sharing is open a device calls out every second and a
//! half that it is there (UDP, to everybody in the network), and answers
//! whoever calls. Nothing is stored and nobody is asked outside the network.
//! The names are only to choose by: anybody can call themself anything. Who
//! it really is, the six figures show (`wire.rs`).
//!
//! Windows lets nobody in from outside until its user allows it, but lets
//! answers to its own calls through. So a computer is found by its calls,
//! and where it cannot be reached a knock asks it to come over instead.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// Where devices listen for calls. Any free port does when it is taken.
pub const FIND_PORT: u16 = 47_811;

const MAGIC: &[u8; 5] = b"SONA1";
const LONGEST_NAME: usize = 120;

pub(crate) type Id = [u8; 16];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// "I am here", to everybody.
    Here,
    /// The same as an answer to one: is not answered again.
    Too,
    /// "Come to me": the token says later which knock it was.
    Knock(Id),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Call {
    pub kind: Kind,
    /// New each time the page is opened.
    pub id: Id,
    /// Where songs are taken (TCP).
    pub port: u16,
    pub computer: bool,
    pub name: String,
}

impl Call {
    pub fn to_bytes(&self) -> Vec<u8> {
        let (kind, token) = match self.kind {
            Kind::Here => (0, [0; 16]),
            Kind::Too => (1, [0; 16]),
            Kind::Knock(token) => (2, token),
        };
        let mut name = self.name.as_str();
        while name.len() > LONGEST_NAME {
            name = &name[..name.char_indices().next_back().map_or(0, |(i, _)| i)];
        }
        [&MAGIC[..], &[kind], &self.id, &token, &self.port.to_be_bytes(), &[self.computer as u8, name.len() as u8], name.as_bytes()].concat()
    }

    pub fn parse(b: &[u8]) -> Option<Call> {
        const HEAD: usize = 5 + 1 + 16 + 16 + 2 + 2;
        if b.len() < HEAD || &b[..5] != MAGIC || b.len() != HEAD + b[HEAD - 1] as usize {
            return None;
        }
        let token = b[22..38].try_into().ok()?;
        let kind = match b[5] { 0 => Kind::Here, 1 => Kind::Too, 2 => Kind::Knock(token), _ => return None };
        let port = u16::from_be_bytes([b[38], b[39]]);
        let name = crate::parcel::clean(std::str::from_utf8(&b[HEAD..]).ok()?, 40);
        (port != 0 && !name.is_empty()).then(|| Call { kind, id: b[6..22].try_into().unwrap(), port, computer: b[40] == 1, name })
    }
}

/// The networks this device is in: its address there, and the address that
/// reaches everybody.
pub(crate) fn networks() -> Vec<(Ipv4Addr, Ipv4Addr, Option<Ipv4Addr>)> {
    let mut all: Vec<_> = if_addrs::get_if_addrs().unwrap_or_default().into_iter().filter_map(|i| match i.addr {
        if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() && !v4.ip.is_unspecified() => Some((v4.ip, v4.netmask, v4.broadcast)),
        _ => None,
    }).collect();
    // A home's network first; tunnels and virtual machines tend to have the
    // other ranges.
    all.sort_by_key(|(ip, ..)| match ip.octets() { [192, 168, ..] => 0, [10, ..] | [172, 16..=31, ..] => 1, [169, 254, ..] => 3, _ => 2 });
    all
}

/// Only devices in the network at hand, never from the internet.
pub(crate) fn is_near(ip: IpAddr) -> bool {
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() { Some(v4) => v4, None => return false },
    };
    v4.is_loopback() || v4.is_private() || v4.is_link_local()
        // Some networks give their guests public addresses.
        || networks().iter().any(|(own, mask, _)| u32::from(*mask) >= 0xffff_0000 && u32::from(*own) & u32::from(*mask) == u32::from(v4) & u32::from(*mask))
}

pub(crate) fn everybody(port: u16) -> Vec<SocketAddr> {
    let mut to: Vec<SocketAddr> = networks().iter().filter_map(|n| n.2).map(|ip| (ip, port).into()).collect();
    to.push((Ipv4Addr::BROADCAST, port).into());
    to.dedup();
    to
}

pub(crate) fn socket(bind: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((bind, port)).or_else(|_| UdpSocket::bind((bind, 0)))?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(std::time::Duration::from_millis(250)))?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_reads_back_and_nonsense_does_not() {
        let call = Call { kind: Kind::Knock([4; 16]), id: [9; 16], port: 5000, computer: true, name: "书房的电脑".into() };
        assert_eq!(Call::parse(&call.to_bytes()), Some(call.clone()));
        for n in 0..call.to_bytes().len() {
            assert_eq!(Call::parse(&call.to_bytes()[..n]), None);
        }
        let mut long = call.to_bytes();
        long.push(0);
        assert_eq!(Call::parse(&long), None);
        let odd = Call { name: "a\n\u{202e}b".into(), ..call.clone() };
        assert_eq!(Call::parse(&odd.to_bytes()).unwrap().name, "ab");
        let endless = Call { name: "歌".repeat(100), ..call };
        assert_eq!(Call::parse(&endless.to_bytes()).unwrap().name, "歌".repeat(40));
    }

    #[test]
    fn nobody_from_the_internet_is_near() {
        for near in ["127.0.0.1", "192.168.1.9", "10.0.2.2", "172.20.10.3", "169.254.3.3", "::ffff:192.168.1.2"] {
            assert!(is_near(near.parse().unwrap()), "{near}");
        }
        for far in ["8.8.8.8", "2001:4860::1", "::1"] {
            assert!(!is_near(far.parse().unwrap()), "{far}");
        }
    }
}
