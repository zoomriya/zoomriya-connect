//! The public address of a UDP socket of our own: the answers come to its
//! owner, who hands them over. For connections iroh does not make, such as
//! guests' (connectd's `webrtc.rs`).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, SocketAddr, SocketAddrV4},
    time::Instant,
};

use tracing::debug;
use zoomriya_proto::addrs::is_public;

use crate::{
    AT_ONCE, ENOUGH, KEEP_OPEN, LEAST, LOOK_AGAIN, RETRY, ROUNDS, START, Seen,
    ask::{Question, WAIT},
    judge,
};

/// Asks for one socket. Does no reading or writing itself.
#[derive(Default)]
pub struct Own {
    start: Vec<SocketAddrV4>,
    todo: VecDeque<SocketAddrV4>,
    asked: HashSet<IpAddr>,
    open: HashMap<SocketAddrV4, Question>,
    good: VecDeque<SocketAddrV4>,
    votes: Vec<(SocketAddrV4, u16)>,
    rounds: usize,
    looking: bool,
    round_ends: Option<Instant>,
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

/// Where the questions start: looked up once by name, then given to
/// [`Own::new`].
pub async fn start_nodes() -> Vec<SocketAddrV4> {
    let mut out = Vec::new();
    for host in START {
        if let Ok(found) = tokio::net::lookup_host(host).await {
            out.extend(found.filter_map(|a| match a {
                SocketAddr::V4(a) => Some(a),
                SocketAddr::V6(_) => None,
            }));
        }
    }
    out
}

impl Own {
    /// Starts looking at the first [`Self::poll`].
    pub fn new(start: Vec<SocketAddrV4>) -> Self {
        Self {
            start,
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
            self.asked.clear();
            self.open.clear();
            self.rounds = 0;
            self.round_ends = None;
            self.todo = std::mem::take(&mut self.good);
            self.todo.extend(&self.start);
        }
        if self.looking && (self.open.is_empty() || self.round_ends.is_none_or(|t| now >= t)) {
            self.open.clear();
            if self.votes.len() < ENOUGH && self.rounds < ROUNDS {
                self.ask(now, &mut out);
            }
            if self.open.is_empty() {
                self.finish(now, port);
            }
        }
        // The router forgets a quiet port.
        if !self.looking
            && matches!(self.seen, Some(Seen::At(_)))
            && self.next_touch.is_none_or(|t| now >= t)
        {
            self.next_touch = Some(now + KEEP_OPEN);
            if let Some(node) = self.good.pop_front() {
                self.good.push_back(node);
                if let Ok(q) = Question::new() {
                    out.push((node, q.packet.clone()));
                    self.open.insert(node, q);
                }
            }
        }
        let wake = if self.looking {
            self.round_ends
        } else {
            [self.next_look, self.next_touch]
                .into_iter()
                .flatten()
                .min()
        };
        (out, wake.unwrap_or(now + WAIT).max(now))
    }

    fn ask(&mut self, now: Instant, out: &mut Vec<(SocketAddrV4, Vec<u8>)>) {
        while self.open.len() < AT_ONCE
            && let Some(n) = self.todo.pop_front()
        {
            let ip = IpAddr::V4(*n.ip());
            if is_public(ip)
                && n.port() != 0
                && self.asked.insert(ip)
                && let Ok(q) = Question::new()
            {
                out.push((n, q.packet.clone()));
                self.open.insert(n, q);
            }
        }
        self.rounds += 1;
        self.round_ends = Some(now + WAIT);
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
        let Some(a) = self.open.get(&from).and_then(|q| q.answer(packet)) else {
            return false;
        };
        self.open.remove(&from);
        if self.looking {
            self.todo.extend(a.nodes);
            if let Some(s) = a.seen.filter(|s| is_public(IpAddr::V4(*s.ip()))) {
                self.votes.push((s, port));
                self.good.push_back(from);
            }
        }
        true
    }
}
