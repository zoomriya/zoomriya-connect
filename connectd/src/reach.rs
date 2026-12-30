//! Being reached from away, with no server:
//! which of the box's addresses work from outside, told to devices that
//! ask on the public servers; and what the home's network is like, for
//! Box Desktop.
//!
//! | Address | Told when |
//! |---|---|
//! | Public IPv6, stable (not the temporary privacy ones) | Always: first, as IPv6 often works where IPv4 cannot |
//! | The home's outside IPv4, as STUN servers saw it, at the box's port | Once known |
//!
//! The router is never asked to open anything. Devices also get the address
//! punching found ([`zoomriya_punch`]), from iroh itself.
//!
//! Home-network addresses are never told: devices learn them at home. While
//! remote access is off, nobody is asked for the box's address and none is
//! told.

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use iroh::Endpoint;
use serde::Serialize;
use zoomriya_keys::secret::MAX_ADDRS;
use zoomriya_proto::addrs::is_public;
use zoomriya_punch::Seen;

use crate::{daemon::Ctx, net};

/// How often the addresses are looked at.
const LOOK: Duration = Duration::from_secs(60);

/// What the box knows about being reached from away.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Reach {
    /// The home's outside IPv4 address, as STUN servers saw it.
    pub outside_ipv4: Option<Ipv4Addr>,
    /// The box's stable public IPv6 addresses.
    pub ipv6: Vec<Ipv6Addr>,
    /// The address and port the internet sees the box's link come from:
    /// devices punch through to it.
    pub punch: Option<SocketAddr>,
    /// The router (or the provider's) uses a new port for every destination:
    /// no punching over IPv4. `None` until known.
    pub strict: Option<bool>,
    /// Where devices are told to find the box.
    pub published: Vec<SocketAddr>,
}

/// What to publish, from iroh's addresses for the box (for IPv6), its stable
/// IPv6 addresses (empty: all count as stable) and the outside IPv4 the
/// internet saw.
pub fn plan(
    addrs: &[SocketAddr],
    stable: &HashSet<Ipv6Addr>,
    outside: Option<Ipv4Addr>,
    port: u16,
) -> Reach {
    let mut r = Reach {
        outside_ipv4: outside,
        ..Reach::default()
    };
    for a in addrs {
        if let IpAddr::V6(ip) = a.ip()
            && is_public(a.ip())
            && (stable.is_empty() || stable.contains(&ip))
            && !r.ipv6.contains(&ip)
        {
            r.ipv6.push(ip);
            r.published.push(*a);
        }
    }
    if let Some(ip) = outside {
        r.published.push(SocketAddr::from((ip, port)));
    }
    r.published.truncate(MAX_ADDRS);
    r
}

/// Keeps the box's reach up to date, for devices that ask and for Box
/// Desktop, until the task is dropped.
pub async fn keep(ctx: Arc<Ctx>, endpoint: Endpoint) {
    let mut away = ctx.away.subscribe();
    let mut seen = ctx.seen.subscribe();
    loop {
        let reach = if *away.borrow_and_update() {
            now(&endpoint, *seen.borrow_and_update(), ctx.cfg.port)
        } else {
            Reach::default()
        };
        if let Ok(mut r) = ctx.reach.lock() {
            *r = reach;
        }
        tokio::select! {
            () = tokio::time::sleep(LOOK) => {}
            r = away.changed() => if r.is_err() { return },
            r = seen.changed() => if r.is_err() { return },
        }
    }
}

fn now(endpoint: &Endpoint, seen: Option<Seen>, port: u16) -> Reach {
    let addrs: Vec<SocketAddr> = endpoint.addr().ip_addrs().copied().collect();
    let outside = seen.map(|s| match s {
        Seen::At(a) => *a.ip(),
        Seen::Strict(ip) => ip,
    });
    let mut reach = plan(&addrs, &net::stable_ipv6(), outside, port);
    (reach.punch, reach.strict) = match seen {
        Some(Seen::At(a)) => (Some(SocketAddr::V4(a)), Some(false)),
        Some(Seen::Strict(_)) => (None, Some(true)),
        None => (None, None),
    };
    reach
}

#[cfg(test)]
mod tests {
    //! Public addresses from ordinary ranges: documentation ranges are
    //! not public, so they would be left out.
    use super::*;

    fn a(s: &str) -> SocketAddr {
        s.parse().expect("addr")
    }
    fn ip(s: &str) -> Ipv4Addr {
        s.parse().expect("ip")
    }

    #[test]
    fn what_gets_published() {
        let stable: HashSet<Ipv6Addr> = ["2a02:1810::7".parse().expect("ip")].into();
        let addrs = [
            a("192.168.1.20:443"),
            a("[fd00::20]:443"),
            a("[2a02:1810::7]:443"),
            a("[2a02:1810::beef]:443"), // temporary: left out
        ];
        let r = plan(&addrs, &stable, Some(ip("81.2.69.142")), 443);
        assert_eq!(
            r.published,
            vec![a("[2a02:1810::7]:443"), a("81.2.69.142:443")]
        );
        assert_eq!(r.ipv6.len(), 1);
    }

    #[test]
    fn nothing_without_a_way_in() {
        let r = plan(
            &[a("192.168.1.20:443"), a("[fd00::20]:443")],
            &HashSet::new(),
            None,
            443,
        );
        assert!(r.published.is_empty());
    }
}
