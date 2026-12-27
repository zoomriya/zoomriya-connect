//! Finds the public IPv4 address and port of an iroh endpoint, so iroh can
//! punch a direct path through both routers.
//!
//! iroh usually learns it from its relay, over UDP. The box's relay is behind
//! Tor, which carries only TCP, so here nodes of the BitTorrent DHT tell it:
//! each answer holds the address the question came from (BEP 42).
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
pub mod own;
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

/// Where to start in the DHT: the nodes its clients commonly start from.
const START: [&str; 4] = [
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
    "relay.pkarr.org:6881",
];
/// Nodes asked at once.
const AT_ONCE: usize = 8;
/// Rounds of questions in one look.
const ROUNDS: usize = 5;
/// Answers that settle it.
const ENOUGH: usize = 5;
/// Fewer answers than this settle nothing: a single node could lie.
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

/// Keeps `ep`'s public IPv4 address known to iroh while `wanted` says so.
/// Reports it in `seen`. Runs until `state`'s sender is gone or `ep` closes.
pub async fn keep<T>(
    ep: Endpoint,
    mut state: watch::Receiver<T>,
    wanted: impl Fn(&T) -> bool,
    seen: watch::Sender<Option<Seen>>,
) -> Result<(), SocketLost> {
    let mut looker = Looker::new(START.iter().map(|s| (*s).to_owned()).collect());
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

/// Each: the address a node saw, and the port it was asked from.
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

/// Asks the DHT, and remembers who answered.
#[derive(Debug)]
struct Looker {
    start: Vec<String>,
    /// Nodes that answered lately.
    good: VecDeque<SocketAddrV4>,
    /// Test nodes are on this machine.
    any_addr: bool,
}

impl Looker {
    fn new(start: Vec<String>) -> Self {
        Self {
            start,
            good: VecDeque::new(),
            any_addr: false,
        }
    }

    /// Sends a question from iroh's port, so the router keeps it open. The
    /// answer goes to iroh, which drops it.
    fn touch(&mut self, port: u16) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(node) = self.good.pop_front() {
            self.good.push_back(node);
            if let Err(e) = share::touch(port, node) {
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
        debug!(
            answers = votes.len(),
            ?found,
            "asked the DHT for our address"
        );
        Ok(found)
    }

    /// Asks until enough nodes agree.
    async fn ask(&mut self, way: Way) -> Result<Votes, SocketLost> {
        let mut todo: VecDeque<SocketAddrV4> = std::mem::take(&mut self.good);
        for host in &self.start {
            if let Ok(found) = tokio::net::lookup_host(host).await {
                todo.extend(found.filter_map(|a| match a {
                    SocketAddr::V4(a) => Some(a),
                    SocketAddr::V6(_) => None,
                }));
            }
        }
        let mut asked = HashSet::new();
        // Each round of `beside` asks from a port of its own, so its
        // answers are turned into iroh's address before they are counted.
        let mut votes = Vec::new();
        for _ in 0..ROUNDS {
            let mut nodes = Vec::new();
            while nodes.len() < AT_ONCE
                && let Some(n) = todo.pop_front()
            {
                // Nodes name other nodes: never let one point us at the home
                // network. One question per machine, so none votes twice.
                let fine = self.any_addr || is_public(IpAddr::V4(*n.ip()));
                if fine && n.port() != 0 && asked.insert(self.voter(n)) {
                    nodes.push(n);
                }
            }
            if nodes.is_empty() {
                break;
            }
            let asked = match way {
                Way::Beside => beside::round(&nodes).await,
                #[cfg(any(target_os = "linux", target_os = "android"))]
                Way::Share(port) => {
                    let r = share::round(port, &nodes).await;
                    if share::lost(port).await {
                        return Err(SocketLost);
                    }
                    r.map(|a| (a, port))
                }
            };
            let (answers, asked_from) = match asked {
                Ok(a) => a,
                Err(e) => {
                    debug!("asking the DHT: {e:#}");
                    break;
                }
            };
            for (node, a) in answers {
                todo.extend(a.nodes);
                if let Some(s) = a.seen
                    && (self.any_addr || is_public(IpAddr::V4(*s.ip())))
                {
                    votes.push((s, asked_from));
                    self.good.push_back(node);
                }
            }
            if votes.len() >= ENOUGH {
                break;
            }
        }
        Ok(votes)
    }

    fn voter(&self, n: SocketAddrV4) -> SocketAddrV4 {
        if self.any_addr {
            n
        } else {
            SocketAddrV4::new(*n.ip(), 0)
        }
    }
}

/// What nodes saw of a question from `asked_from`, turned into what they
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

/// What most nodes agree on. Each vote: the address a node saw, and the port
/// it was asked from.
fn judge(votes: &[(SocketAddrV4, u16)], port: u16) -> Option<Seen> {
    if votes.len() < LEAST {
        return None;
    }
    let most = |n: usize| n * 2 > votes.len();
    let mut at = HashMap::<SocketAddrV4, usize>::new();
    let mut ips = HashMap::<Ipv4Addr, HashSet<(u16, u16)>>::new();
    let mut from_ip = HashMap::<Ipv4Addr, usize>::new();
    for (s, from) in votes {
        if let Some(Seen::At(a)) = moved(Seen::At(*s), *from, port) {
            *at.entry(a).or_default() += 1;
        }
        ips.entry(*s.ip()).or_default().insert((s.port(), *from));
        *from_ip.entry(*s.ip()).or_default() += 1;
    }
    if let Some((a, _)) = at.iter().find(|(_, n)| most(**n)) {
        return Some(Seen::At(*a));
    }
    let (ip, _) = from_ip.iter().find(|(_, n)| most(**n))?;
    // One address, but more ports than we asked from: strict.
    let ports = ips.get(ip)?;
    let sources: HashSet<u16> = ports.iter().map(|(_, from)| *from).collect();
    (ports.len() > sources.len()).then_some(Seen::Strict(*ip))
}

#[cfg(test)]
mod tests;
