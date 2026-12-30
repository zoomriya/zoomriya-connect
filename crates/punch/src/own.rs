//! The public address of a UDP socket of our own: the answers come to its
//! owner, who hands them over. For connections iroh does not make, such as
//! guests' (connectd's `webrtc.rs`).

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr, SocketAddrV4},
    time::{Duration, Instant},
};

use tokio::sync::oneshot;
use tracing::debug;
use zoomriya_proto::addrs::is_public;

use crate::{
    KEEP_OPEN, LEAST, LOOK_AGAIN, RETRY, Seen,
    ask::{Question, WAIT},
    judge,
};

/// How soon to see whether the names have been looked up.
const NAMES_AGAIN: Duration = Duration::from_millis(100);

/// Asks for one socket. Does no reading or writing itself.
#[derive(Default)]
pub struct Own {
    servers: Vec<SocketAddrV4>,
    /// Whether `servers` come from looking the public ones up by name, again
    /// before every look: the first time the internet may not be there yet,
    /// and their addresses change.
    by_name: bool,
    /// The names being looked up now.
    names: Option<oneshot::Receiver<Vec<SocketAddrV4>>>,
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
    /// Asks the public servers. Needs tokio.
    pub fn public() -> Self {
        Self {
            by_name: true,
            ..Self::default()
        }
    }

    /// Asks `servers`. Starts looking at the first [`Self::poll`].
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
        let due = !self.looking && self.next_look.is_none_or(|t| now >= t);
        if due && self.names_ready() {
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
        // While names are looked up, soon again.
        let wake = if self.names.is_some() {
            Some(now + NAMES_AGAIN)
        } else {
            wake
        };
        (out, wake.unwrap_or(now + WAIT).max(now))
    }

    /// Looks the servers up by name if they come from that; whether they are
    /// known now. Without an answer, the earlier addresses are asked again.
    fn names_ready(&mut self) -> bool {
        if !self.by_name {
            return true;
        }
        let Some(names) = &mut self.names else {
            let (found, names) = oneshot::channel();
            tokio::spawn(async move {
                let _ = found.send(crate::servers::known().await);
            });
            self.names = Some(names);
            return false;
        };
        match names.try_recv() {
            Ok(found) if !found.is_empty() => self.servers = found,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            _ => {}
        }
        self.names = None;
        true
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

#[cfg(test)]
mod tests {
    use super::*;

    /// With no server known, as when the box starts before the internet is
    /// there, the names are looked up again at every look.
    #[tokio::test]
    async fn names_are_looked_up_again() {
        let mut o = Own::public();
        let t = Instant::now();
        for look in 0..3 {
            let now = t + look * (RETRY + WAIT);
            o.poll(now, 5000);
            assert!(o.names.is_some(), "look {look}");
            // Nothing found.
            let (found, names) = oneshot::channel();
            found.send(Vec::new()).expect("sent");
            o.names = Some(names);
            o.poll(now, 5000);
            assert!(o.names.is_none() && o.looked());
        }
        // The internet is back, and the servers are asked.
        let now = t + 3 * (RETRY + WAIT);
        o.poll(now, 5000);
        let (found, names) = oneshot::channel();
        let server: SocketAddrV4 = "81.2.69.142:3478".parse().expect("address");
        found.send(vec![server]).expect("sent");
        o.names = Some(names);
        let (asked, _) = o.poll(now, 5000);
        assert_eq!(
            asked.iter().map(|(to, _)| *to).collect::<Vec<_>>(),
            [server]
        );
    }
}
