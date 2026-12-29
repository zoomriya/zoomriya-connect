//! Which port a strict router just used, when it counts up.
//!
//! A strict router gives every new destination a new public port, so no
//! address found beforehand holds. Many of them take the next number each
//! time. So: ask from a new port, send to the other side, ask again from
//! another new port. The router's port for the other side lies between the
//! two answers, with those of whatever else the home sent meanwhile.
//!
//! The other side then sends to each port in between. That works when the
//! other side's own router is not strict: one of the two has to have an
//! address that holds.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddrV4},
    sync::Mutex,
    time::{Duration, Instant},
};

use tracing::debug;

use crate::{beside, servers};

/// Most ports named. More in between: the router picks at random, or the
/// home is too busy to tell.
pub const MOST: u16 = 24;
/// Servers asked, each time.
const ASKED: usize = 4;
/// Between the first questions and sending: they pass the router in order.
const ORDER: Duration = Duration::from_millis(30);
/// How long the first packets to the other side take to leave.
const LEAVE: Duration = Duration::from_millis(120);
/// While packets went out this lately, the router still uses the same port.
const SAME_PORT: Duration = Duration::from_secs(25);
/// After this it does not any more.
const FORGOTTEN: Duration = Duration::from_secs(5 * 60);

#[derive(Debug)]
struct Sent {
    last: Instant,
    ports: Vec<SocketAddrV4>,
}

/// Finds the ports, and remembers them while the router does.
#[derive(Debug, Default)]
pub struct Counter {
    servers: tokio::sync::Mutex<Vec<SocketAddrV4>>,
    sent: Mutex<HashMap<SocketAddrV4, Sent>>,
}

impl Counter {
    /// Calls `send`, which starts sending from iroh's port to `to`, and says
    /// at which addresses the other side may see it. Empty when the router
    /// does not count up.
    pub async fn around(&self, to: SocketAddrV4, send: impl FnOnce()) -> Vec<SocketAddrV4> {
        let known = self.known(to);
        if let Some((ports, true)) = known {
            send();
            return ports;
        }
        // One at a time: two at once would count each other's ports.
        let mut servers = self.servers.lock().await;
        if servers.len() < ASKED {
            *servers = answering().await;
        }
        let ask: Vec<_> = servers.iter().copied().take(ASKED).collect();
        let (before, after) = tokio::join!(beside::round(&ask), async {
            tokio::time::sleep(ORDER).await;
            send();
            tokio::time::sleep(LEAVE).await;
            beside::round(&ask).await
        });
        let seen = |r: anyhow::Result<(beside::Answers, u16)>| {
            r.map(|(a, _)| a.into_iter().map(|(_, seen)| seen).collect())
                .unwrap_or_default()
        };
        let (before, after): (Vec<_>, Vec<_>) = (seen(before), seen(after));
        let mut ports = between(&before, &after);
        if ports.is_empty() {
            // Servers that are gone or say something else: looked up again.
            servers.clear();
        }
        drop(servers);
        debug!(
            ?before,
            ?after,
            found = ports.len(),
            "the router's next ports"
        );
        // The router may still use the port from before.
        for p in known.into_iter().flat_map(|(p, _)| p) {
            if ports.len() < usize::from(MOST) && !ports.contains(&p) {
                ports.push(p);
            }
        }
        if let Ok(mut sent) = self.sent.lock()
            && !ports.is_empty()
        {
            let last = Instant::now();
            let ports = ports.clone();
            sent.insert(to, Sent { last, ports });
        }
        ports
    }

    /// The addresses found for `to`, and whether they surely still hold.
    fn known(&self, to: SocketAddrV4) -> Option<(Vec<SocketAddrV4>, bool)> {
        let mut sent = self.sent.lock().ok()?;
        sent.retain(|_, s| s.last.elapsed() < FORGOTTEN);
        let s = sent.get_mut(&to)?;
        let holds = s.last.elapsed() < SAME_PORT;
        if holds {
            s.last = Instant::now();
        }
        Some((s.ports.clone(), holds))
    }
}

/// The STUN servers that answer.
async fn answering() -> Vec<SocketAddrV4> {
    let known = servers::known().await;
    let answers = beside::round(&known).await;
    answers.map_or_else(
        |_| Vec::new(),
        |(a, _)| a.into_iter().map(|(server, _)| server).collect(),
    )
}

/// The addresses after the last one `before` and before the first one
/// `after`.
fn between(before: &[SocketAddrV4], after: &[SocketAddrV4]) -> Vec<SocketAddrV4> {
    let ip = |s: &[SocketAddrV4]| -> Option<Ipv4Addr> {
        let first = *s.first()?.ip();
        s.iter().all(|a| *a.ip() == first).then_some(first)
    };
    let (Some(ip), true) = (ip(before), ip(before) == ip(after)) else {
        return Vec::new();
    };
    let last = before.iter().map(SocketAddrV4::port).max().unwrap_or(0);
    let first = after.iter().map(SocketAddrV4::port).min().unwrap_or(0);
    match first.checked_sub(last) {
        Some(n) if n > 1 && n <= MOST + 1 => (last + 1..first)
            .map(|p| SocketAddrV4::new(ip, p))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(ports: &[u16]) -> Vec<SocketAddrV4> {
        ports
            .iter()
            .map(|p| SocketAddrV4::new(Ipv4Addr::new(81, 2, 69, 142), *p))
            .collect()
    }

    #[test]
    fn the_port_lies_between_the_two_answers() {
        // Answers come in any order.
        assert_eq!(
            between(&seen(&[5002, 5001, 5003]), &seen(&[5007, 5006, 5008])),
            seen(&[5004, 5005])
        );
        // Nothing in between, at random, too many, no answer.
        assert!(between(&seen(&[5001]), &seen(&[5002])).is_empty());
        assert!(between(&seen(&[61000, 9000]), &seen(&[40000, 1500])).is_empty());
        assert!(between(&seen(&[5000]), &seen(&[5000 + MOST + 2])).is_empty());
        assert_eq!(
            between(&seen(&[5000]), &seen(&[5001 + MOST])).len(),
            usize::from(MOST)
        );
        assert!(between(&[], &seen(&[5])).is_empty());
        // Two lines to the internet: no telling which.
        let other = [SocketAddrV4::new(Ipv4Addr::new(81, 2, 69, 143), 5003)];
        assert!(between(&seen(&[5001]), &other).is_empty());
    }

    /// By hand, behind a strict router that counts up: the port another server
    /// then sees must be among those found.
    #[tokio::test]
    #[ignore = "asks real STUN servers"]
    async fn on_this_network() {
        let servers = answering().await;
        let to = *servers.last().expect("a server");
        let (mut right, mut found) = (0, Vec::new());
        for _ in 0..12 {
            let counter = Counter::default();
            *counter.servers.lock().await = servers[..ASKED.min(servers.len())].to_vec();
            let mut theirs = None;
            let ports = counter
                .around(to, || {
                    theirs = Some(tokio::spawn(async move { beside::round(&[to]).await }));
                })
                .await;
            let (answers, _) = theirs.expect("sent").await.expect("ends").expect("asks");
            let Some(saw) = answers.first().map(|(_, seen)| *seen) else {
                continue;
            };
            right += usize::from(ports.contains(&saw));
            found.push(ports.len());
        }
        println!(
            "right {right} of {}, ports named each time {found:?}",
            found.len()
        );
        assert!(right * 4 >= found.len() * 3, "{right} of {}", found.len());
    }
}
