//! One question to a STUN server (RFC 8489, a binding request), and its
//! answer.

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};

use anyhow::Result;

/// In every STUN message.
const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
/// A message's first part.
const HEAD: usize = 20;

/// How long a server gets to answer.
pub const WAIT: Duration = Duration::from_secs(1);
/// The largest answer read.
pub const LARGEST: usize = 2048;

/// A question, with a new random ID each time, so servers cannot link them.
pub struct Question {
    tag: [u8; 12],
    /// The packet to send.
    pub packet: Vec<u8>,
}

impl Question {
    /// A new question, with nothing in it but its ID.
    pub fn new() -> Result<Self> {
        let mut tag = [0u8; 12];
        getrandom::fill(&mut tag).map_err(|e| anyhow::anyhow!("random numbers: {e}"))?;
        let mut packet = vec![0, 1, 0, 0];
        packet.extend(COOKIE);
        packet.extend(tag);
        Ok(Self { tag, packet })
    }

    /// The address the server saw the question come from, if `packet` is an
    /// answer to this question.
    pub fn answer(&self, packet: &[u8]) -> Option<SocketAddrV4> {
        let (head, _) = packet.split_at_checked(HEAD)?;
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
        // 0x0101: a binding request's good answer.
        if head[..2] != [1, 1] || head[4..8] != COOKIE || head[8..] != self.tag {
            return None;
        }
        let mut rest = packet.get(HEAD..HEAD + len)?;
        let mut plain = None;
        while let Some((&[t0, t1, l0, l1], body)) = rest.split_first_chunk::<4>() {
            let len = usize::from(u16::from_be_bytes([l0, l1]));
            let value = body.get(..len)?;
            match (u16::from_be_bytes([t0, t1]), value) {
                // XOR-MAPPED-ADDRESS over IPv4: some routers rewrite
                // addresses they see in packets, so this one is hidden from
                // them.
                (0x20, &[_, 1, p0, p1, a, b, c, d]) => {
                    let [x0, x1, x2, x3] = COOKIE;
                    return Some(address(
                        [p0 ^ x0, p1 ^ x1],
                        [a ^ x0, b ^ x1, c ^ x2, d ^ x3],
                    ));
                }
                // MAPPED-ADDRESS, from older servers.
                (0x01, &[_, 1, p0, p1, a, b, c, d]) => {
                    plain = Some(address([p0, p1], [a, b, c, d]));
                }
                _ => {}
            }
            // Each value is filled up to 4 bytes.
            rest = body.get(len.next_multiple_of(4)..).unwrap_or_default();
        }
        plain
    }
}

fn address(port: [u8; 2], ip: [u8; 4]) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::from(ip), u16::from_be_bytes(port))
}
