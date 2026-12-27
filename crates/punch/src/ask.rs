//! One question to a DHT node (BEP 5 `find_node`), and its answer.

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};

use anyhow::Result;

/// How long a node gets to answer.
pub const WAIT: Duration = Duration::from_secs(1);
/// The largest answer read.
pub const LARGEST: usize = 2048;

/// What a node said.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// The address it saw the question come from.
    pub seen: Option<SocketAddrV4>,
    /// Other nodes it knows.
    pub nodes: Vec<SocketAddrV4>,
}

/// A question, with a new random ID each time, so nodes cannot link them.
pub struct Question {
    tag: [u8; 4],
    /// The packet to send.
    pub packet: Vec<u8>,
}

impl Question {
    /// A new question.
    pub fn new() -> Result<Self> {
        let mut r = [0u8; 44];
        getrandom::fill(&mut r).map_err(|e| anyhow::anyhow!("random numbers: {e}"))?;
        let mut tag = [0u8; 4];
        tag.copy_from_slice(&r[40..]);
        let mut p = b"d1:ad2:id20:".to_vec();
        p.extend_from_slice(&r[..20]);
        p.extend_from_slice(b"6:target20:");
        p.extend_from_slice(&r[20..40]);
        // `ro` (BEP 43): we answer nothing, so nodes should not list us.
        p.extend_from_slice(b"e1:q9:find_node2:roi1e1:t4:");
        p.extend_from_slice(&tag);
        p.extend_from_slice(b"1:y1:qe");
        Ok(Self { tag, packet: p })
    }

    /// The answer in `packet`, if it is one to this question.
    pub fn answer(&self, packet: &[u8]) -> Option<Answer> {
        let mut top = Reader(packet);
        top.start_dict()?;
        let (mut tag, mut seen, mut nodes) = (None, None, &[][..]);
        while let Some(key) = top.key()? {
            match key {
                b"t" => tag = Some(top.bytes()?),
                b"ip" => seen = address(top.bytes()?),
                b"r" => {
                    top.start_dict()?;
                    while let Some(key) = top.key()? {
                        match key {
                            b"nodes" => nodes = top.bytes()?,
                            _ => top.skip()?,
                        }
                    }
                }
                _ => top.skip()?,
            }
        }
        (tag? == self.tag).then(|| Answer {
            seen,
            // Each: a 20 byte ID, then the address.
            nodes: nodes
                .as_chunks::<26>()
                .0
                .iter()
                .filter_map(|n| address(&n[20..]))
                .collect(),
        })
    }
}

/// Reads bencode (BEP 3) from anybody: no recursion and no copies, so no
/// packet can use up the stack or memory.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }

    fn start_dict(&mut self) -> Option<()> {
        (self.take()? == b'd').then_some(())
    }

    /// The next key, or `Some(None)` at the dictionary's end.
    fn key(&mut self) -> Option<Option<&'a [u8]>> {
        if self.0.first()? == &b'e' {
            self.take()?;
            return Some(None);
        }
        self.bytes().map(Some)
    }

    /// `<length>:<bytes>`
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let mut len = 0usize;
        loop {
            match self.take()? {
                b':' => break,
                d @ b'0'..=b'9' => len = len.checked_mul(10)?.checked_add((d - b'0').into())?,
                _ => return None,
            }
        }
        let (b, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(b)
    }

    /// Skips one value, whatever is in it.
    fn skip(&mut self) -> Option<()> {
        let mut depth = 0usize;
        loop {
            match *self.0.first()? {
                b'd' | b'l' => {
                    self.take()?;
                    depth += 1;
                }
                b'e' => {
                    self.take()?;
                    depth = depth.checked_sub(1)?;
                }
                b'i' => while self.take()? != b'e' {},
                _ => {
                    self.bytes()?;
                }
            }
            if depth == 0 {
                return Some(());
            }
        }
    }
}

/// An IPv4 address and port in 6 bytes.
fn address(b: &[u8]) -> Option<SocketAddrV4> {
    let b: [u8; 6] = b.try_into().ok()?;
    Some(SocketAddrV4::new(
        Ipv4Addr::new(b[0], b[1], b[2], b[3]),
        u16::from_be_bytes([b[4], b[5]]),
    ))
}
