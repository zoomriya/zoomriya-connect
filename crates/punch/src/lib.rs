//! Finds the public IPv4 address and port of an iroh endpoint, so iroh can
//! punch a direct path through both routers.
//!
//! iroh usually learns it from its relay, over UDP. The box's relay is behind
//! Tor, which carries only TCP, so here public STUN servers tell it ([`STUN`]):
//! each answer holds the address the question came from (RFC 8489).
//!
//! | Way | Where | Finds the address when |
//! |---|---|---|
//! | `beside`, first: ask from another port | Everywhere | The router keeps port numbers as they are |
//! | `share`, if it changes them: ask from iroh's own port | Linux, the box among it | The router uses one port for every destination |
//!
//! A strict router uses a new port for every destination: no address holds
//! then. If it counts up, [`counter`] tells the port it used, for the other
//! side to send to; if not, the connection stays on the relay unless IPv6
//! works.
//! IPv6 needs none of this: iroh knows those addresses itself.

mod ask;
mod beside;
pub mod counter;
pub mod opening;
pub mod own;
mod servers;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod share;

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use iroh::{Endpoint, EndpointAddr, Watcher};
use tokio::sync::watch;
use tracing::{debug, info};
use zoomriya_proto::addrs::is_public;

pub use servers::STUN;

/// Fewer answers than this settle nothing: a single server could lie.
const LEAST: usize = 3;
/// A connection at home is up before this, and then nobody is asked.
const GRACE: Duration = Duration::from_millis(1500);
/// Routers forget a quiet UDP port after about 30 seconds.
const KEEP_OPEN: Duration = Duration::from_secs(20);
/// How often everything is asked again, though nothing seems changed.
const LOOK_AGAIN: Duration = Duration::from_secs(5 * 60);
/// The wait after a look that found no address.
const RETRY: Duration = Duration::from_secs(60);

/// How the internet sees an endpoint over IPv4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// At this address, whoever it talks to: punching can work.
    At(SocketAddrV4),
    /// At this address with a port that changes with every destination:
    /// punching over IPv4 needs [`counter`].
    Strict(Ipv4Addr),
}

impl Seen {
    fn at(self) -> Option<SocketAddrV4> {
        match self {
            Self::At(a) => Some(a),
            Self::Strict(_) => None,
        }
    }
}

/// iroh lost its socket and cannot open it again by itself: it reaches only
/// its relay until a new endpoint is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SocketLost;

/// This network's public IPv4 address, whatever port the router uses.
pub async fn outside() -> Option<Ipv4Addr> {
    let votes = Looker::default().ask(Way::Beside).await.ok()?;
    most_seen(&votes)
}

/// How the internet sees a new port of this machine, and how many answered.
/// For checks by hand: whether the port is the same for every destination,
/// not which one iroh's own gets.
pub async fn check() -> (usize, Option<Seen>) {
    let votes = Looker::default().ask(Way::Beside).await.unwrap_or_default();
    (votes.len(), judge_a_round(&votes))
}

/// Judges the port that got the most answers, on its own.
fn judge_a_round(votes: &[(SocketAddrV4, u16)]) -> Option<Seen> {
    let from = |port| {
        votes
            .iter()
            .filter(|(_, f)| *f == port)
            .copied()
            .collect::<Vec<_>>()
    };
    let best = votes.iter().map(|(_, f)| from(*f)).max_by_key(Vec::len)?;
    judge(&best, best.first()?.1)
}

/// Keeps `ep`'s public IPv4 address known to iroh while `wanted` says so.
/// Reports it in `seen`. Runs until `state`'s sender is gone or `ep` closes.
pub async fn keep<T>(
    ep: Endpoint,
    mut state: watch::Receiver<T>,
    wanted: impl Fn(&T) -> bool,
    seen: watch::Sender<Option<Seen>>,
) -> Result<(), SocketLost> {
    let mut looker = Looker::default();
    let mut told: Option<SocketAddrV4> = None;
    let mut addrs = ep.watch_addr();
    loop {
        if state.wait_for(|s| wanted(s)).await.is_err() || ep.is_closed() {
            return Ok(());
        }
        tokio::time::sleep(GRACE).await;
        while wanted(&state.borrow_and_update()) {
            let Some(port) = ipv4_port(&ep) else {
                return Ok(());
            };
            let network = own_addrs(&addrs.get(), told);
            let found = looker.look(port).await?;
            let now = found.map(|f| f.seen);
            let at = now.and_then(Seen::at);
            if at != told {
                if let Some(old) = told {
                    ep.remove_external_addr(&old.into()).await;
                }
                if let Some(new) = at {
                    ep.add_external_addr(new.into()).await;
                }
                told = at;
            }
            if *seen.borrow() != now {
                info!(?now, "this network's public IPv4 address");
                seen.send_replace(now);
            }
            let again = tokio::time::sleep(if at.is_some() { LOOK_AGAIN } else { RETRY });
            let mut touch = tokio::time::interval(KEEP_OPEN);
            tokio::pin!(again);
            loop {
                tokio::select! {
                    () = &mut again => break,
                    // The router chose the port: keep it from forgetting it.
                    _ = touch.tick(), if found.is_some_and(|f| f.shared) => looker.touch(port),
                    // Another network: another address.
                    a = addrs.updated() => match a {
                        Ok(a) if own_addrs(&a, told) == network => {}
                        Ok(_) => {
                            tokio::time::sleep(GRACE).await;
                            break;
                        }
                        Err(_) => return Ok(()),
                    },
                    // Not wanted any more, or gone: the loops above see which.
                    () = async { drop(state.wait_for(|s| !wanted(s)).await) } => break,
                }
            }
            if state.has_changed().is_err() || ep.is_closed() {
                return Ok(());
            }
        }
    }
}

/// iroh's addresses on this network, without the one it got from here.
fn own_addrs(addr: &EndpointAddr, told: Option<SocketAddrV4>) -> BTreeSet<SocketAddr> {
    addr.ip_addrs()
        .copied()
        .filter(|a| Some(*a) != told.map(SocketAddr::V4))
        .collect()
}

/// The port iroh uses for IPv4.
fn ipv4_port(ep: &Endpoint) -> Option<u16> {
    ep.bound_sockets()
        .iter()
        .find(|a| a.is_ipv4())
        .map(SocketAddr::port)
}

/// Each: the address a server saw, and the port it was asked from.
type Votes = Vec<(SocketAddrV4, u16)>;

/// The port questions leave from.
#[derive(Debug, Clone, Copy)]
enum Way {
    /// One of their own.
    Beside,
    /// iroh's.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Share(u16),
}

/// A look's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Found {
    seen: Seen,
    /// Found from iroh's own port, which the router maps to another.
    shared: bool,
}

/// Asks, and remembers who answered.
#[derive(Debug, Default)]
struct Looker {
    /// Those that answered lately.
    good: VecDeque<SocketAddrV4>,
    /// Test servers, on this machine.
    test: Vec<String>,
}

impl Looker {
    /// Sends a question from iroh's port, so the router keeps it open. The
    /// answer goes to iroh, which drops it.
    fn touch(&mut self, port: u16) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(server) = self.good.pop_front() {
            self.good.push_back(server);
            if let Err(e) = share::touch(port, server) {
                debug!("keeping the port open: {e:#}");
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let _ = port;
    }

    /// How the internet sees iroh's `port`: from another port if that tells,
    /// else from its own.
    async fn look(&mut self, port: u16) -> Result<Option<Found>, SocketLost> {
        let votes = self.ask(Way::Beside).await?;
        let found = judge(&votes, port).map(|seen| Found {
            seen,
            shared: false,
        });
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let found = if found.is_none() && votes.len() >= LEAST {
            let votes = self.ask(Way::Share(port)).await?;
            judge(&votes, port).map(|seen| Found { seen, shared: true })
        } else {
            found
        };
        debug!(answers = votes.len(), ?found, "asked for our address");
        Ok(found)
    }

    /// Asks every server once.
    async fn ask(&mut self, way: Way) -> Result<Votes, SocketLost> {
        let servers = if self.test.is_empty() {
            servers::known().await
        } else {
            servers::look_up(&self.test).await
        };
        self.good.clear();
        let got = match way {
            Way::Beside => beside::round(&servers).await,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Way::Share(port) => {
                let r = share::round(port, &servers).await;
                if share::lost(port).await {
                    return Err(SocketLost);
                }
                r.map(|a| (a, port))
            }
        };
        let (answers, asked_from) = match got {
            Ok(a) => a,
            Err(e) => {
                debug!("asking for our address: {e:#}");
                return Ok(Vec::new());
            }
        };
        let mut votes = Vec::new();
        for (server, seen) in answers {
            if !self.test.is_empty() || is_public(IpAddr::V4(*seen.ip())) {
                votes.push((seen, asked_from));
                self.good.push_back(server);
            }
        }
        Ok(votes)
    }
}

/// The IPv4 address most saw, if enough answered.
fn most_seen(votes: &[(SocketAddrV4, u16)]) -> Option<Ipv4Addr> {
    let mut ips = HashMap::<Ipv4Addr, usize>::new();
    for (s, _) in votes {
        *ips.entry(*s.ip()).or_default() += 1;
    }
    let (ip, n) = ips.into_iter().max_by_key(|(_, n)| *n)?;
    (votes.len() >= LEAST && n * 2 > votes.len()).then_some(ip)
}

/// What servers saw of a question from `asked_from`, turned into what they
/// would see of iroh's `port`. Only the same when it was iroh's port, or when
/// the router keeps port numbers.
fn moved(seen: Seen, asked_from: u16, port: u16) -> Option<Seen> {
    match seen {
        Seen::At(a) if asked_from == port => Some(Seen::At(a)),
        Seen::At(a) if a.port() == asked_from => Some(Seen::At(SocketAddrV4::new(*a.ip(), port))),
        Seen::At(_) => None,
        strict @ Seen::Strict(_) => Some(strict),
    }
}

/// What most agree on. Each vote: the address a server saw, and the port
/// it was asked from.
fn judge(votes: &[(SocketAddrV4, u16)], port: u16) -> Option<Seen> {
    if votes.len() < LEAST {
        return None;
    }
    let most = |n: usize| n * 2 > votes.len();
    let mut at = HashMap::<SocketAddrV4, usize>::new();
    let mut ips = HashMap::<Ipv4Addr, HashSet<(u16, u16)>>::new();
    for (s, from) in votes {
        if let Some(Seen::At(a)) = moved(Seen::At(*s), *from, port) {
            *at.entry(a).or_default() += 1;
        }
        ips.entry(*s.ip()).or_default().insert((s.port(), *from));
    }
    if let Some((a, _)) = at.iter().find(|(_, n)| most(**n)) {
        return Some(Seen::At(*a));
    }
    let ip = most_seen(votes)?;
    // One address, but more ports than we asked from: strict.
    let ports = ips.get(&ip)?;
    let sources: HashSet<u16> = ports.iter().map(|(_, from)| *from).collect();
    (ports.len() > sources.len()).then_some(Seen::Strict(ip))
}

#[cfg(test)]
mod tests;
