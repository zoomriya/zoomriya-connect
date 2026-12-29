//! The public address of a UDP socket of our own: the answers come to its
//! owner, who hands them over. For connections iroh does not make, such as
//! guests' (connectd's `webrtc.rs`).

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr, SocketAddrV4},
    time::Instant,
};

use tracing::debug;
use zoomriya_proto::addrs::is_public;

use crate::{
    KEEP_OPEN, LEAST, LOOK_AGAIN, RETRY, Seen,
    ask::{Question, WAIT},
    judge,
};

/// Whom to ask: looked up once by name, then given to [`Own::new`].
pub use crate::servers::known;

/// Asks for one socket. Does no reading or writing itself.
#[derive(Default)]
pub struct Own {
    servers: Vec<SocketAddrV4>,
    open: HashMap<SocketAddrV4, Question>,
    /// Those that answered in the last look.
    good: VecDeque<SocketAddrV4>,
    votes: Vec<(SocketAddrV4, u16)>,
    looking: bool,
    look_ends: Option<Instant>,
    next_look: Option<Instant>,
    next_touch: Option<Instant>,
    seen: Option<Seen>,
    looked: bool,
}

impl std::fmt::Debug for Own {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Own").field("seen", &self.seen).finish()
    }
}

impl Own {
    /// Starts looking at the first [`Self::poll`].
    pub fn new(servers: Vec<SocketAddrV4>) -> Self {
        Self {
            servers,
            ..Self::default()
        }
    }

    /// The address, once known.
    pub fn seen(&self) -> Option<Seen> {
        self.seen
    }

    /// Whether the first look is over, with or without an address.
    pub fn looked(&self) -> bool {
        self.looked
    }

    /// What to send now from the socket on local `port`, and when to ask
    /// again at the latest.
    pub fn poll(&mut self, now: Instant, port: u16) -> (Vec<(SocketAddrV4, Vec<u8>)>, Instant) {
        let mut out = Vec::new();
        if !self.looking && self.next_look.is_none_or(|t| now >= t) {
            self.looking = true;
            self.votes.clear();
            self.good.clear();
            self.open.clear();
            for server in self.servers.clone() {
                self.ask(server, &mut out);
            }
            self.look_ends = Some(now + WAIT);
        }
        if self.looking && (self.open.is_empty() || self.look_ends.is_none_or(|t| now >= t)) {
            self.open.clear();
            self.finish(now, port);
        }
        // The router forgets a quiet port.
        if !self.looking
            && matches!(self.seen, Some(Seen::At(_)))
            && self.next_touch.is_none_or(|t| now >= t)
        {
            self.next_touch = Some(now + KEEP_OPEN);
            if let Some(server) = self.good.pop_front() {
                self.good.push_back(server);
                self.ask(server, &mut out);
            }
        }
        let wake = if self.looking {
            self.look_ends
        } else {
            [self.next_look, self.next_touch]
                .into_iter()
                .flatten()
                .min()
        };
        (out, wake.unwrap_or(now + WAIT).max(now))
    }

    fn ask(&mut self, server: SocketAddrV4, out: &mut Vec<(SocketAddrV4, Vec<u8>)>) {
        if let Ok(q) = Question::new() {
            out.push((server, q.packet.clone()));
            self.open.insert(server, q);
        }
    }

    fn finish(&mut self, now: Instant, port: u16) {
        self.looking = false;
        self.looked = true;
        // A look nobody answered says nothing new.
        if self.votes.len() >= LEAST {
            self.seen = judge(&self.votes, port);
        }
        debug!(answers = self.votes.len(), seen = ?self.seen, "own socket's address");
        self.next_look = Some(
            now + if self.seen.is_some() {
                LOOK_AGAIN
            } else {
                RETRY
            },
        );
    }

    /// Whether `packet` was an answer to a question here.
    pub fn receive(&mut self, from: SocketAddr, packet: &[u8], port: u16) -> bool {
        let SocketAddr::V4(from) = from else {
            return false;
        };
        let Some(seen) = self.open.get(&from).and_then(|q| q.answer(packet)) else {
            return false;
        };
        self.open.remove(&from);
        if self.looking && is_public(IpAddr::V4(*seen.ip())) {
            self.votes.push((seen, port));
            self.good.push_back(from);
        }
        true
    }
}
