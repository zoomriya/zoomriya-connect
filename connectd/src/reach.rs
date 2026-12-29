//! Being reached from away, with no server:
//! which of the box's addresses work from outside, told to devices that
//! ask on the public servers; and what the home's network is like, for
//! Box Desktop.
//!
//! | Address | Told when |
//! |---|---|
//! | Public IPv6, stable (not the temporary privacy ones) | Always: first, as IPv6 often works where IPv4 cannot |
//! | The port the router opened for the box (UPnP, PCP, NAT-PMP) | When the router allowed it and its own outside address is public |
//! | The home's outside IPv4, as STUN servers saw it, at the box's port | When the router opened nothing: works if someone forwarded the port |
//!
//! A router whose own outside address is private, shared (100.64/10) or not
//! what the internet sees sits behind a second NAT, usually the provider's
//! CGNAT: no IPv4 address of the box can be reached then, and none is told.
//!
//! Home-network addresses are never told: devices learn them at home.

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
    num::NonZeroU16,
    sync::Arc,
    time::{Duration, Instant},
};

use iroh::Endpoint;
use serde::Serialize;
use zoomriya_keys::secret::MAX_ADDRS;
use zoomriya_proto::addrs::is_public;
use zoomriya_punch::Seen;

use crate::{daemon::Ctx, net};

/// How often the addresses are looked at.
const LOOK: Duration = Duration::from_secs(60);
/// How often the outside address is asked for though nothing changed.
const ASK_AGAIN: Duration = Duration::from_secs(5 * 60);

/// What the box knows about being reached from away.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Reach {
    /// The home's outside IPv4 address, as STUN servers saw it.
    pub outside_ipv4: Option<Ipv4Addr>,
    /// The address and port the router opened for the box.
    pub port_mapped: Option<SocketAddr>,
    /// The box's stable public IPv6 addresses.
    pub ipv6: Vec<Ipv6Addr>,
    /// A second NAT before the internet (the provider's CGNAT, or a router
    /// behind another): `None` when the router did not say.
    pub double_nat: Option<bool>,
    /// The address and port the internet sees the box's link come from, when
    /// the router opened no port: devices punch through to it.
    pub punch: Option<SocketAddr>,
    /// The router (or the provider's) uses a new port for every destination:
    /// no punching over IPv4. `None` until known.
    pub strict: Option<bool>,
    /// Where devices are told to find the box.
    pub published: Vec<SocketAddr>,
}

/// 100.64.0.0/10, the providers' shared space (CGNAT).
fn is_shared(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

/// What to publish, from iroh's addresses for the box (for IPv6), its stable
/// IPv6 addresses (empty: all count as stable), the router's mapping and the
/// outside IPv4 the internet saw.
pub fn plan(
    addrs: &[SocketAddr],
    stable: &HashSet<Ipv6Addr>,
    mapped: Option<SocketAddrV4>,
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
    r.double_nat = mapped.map(|m| {
        let ip = *m.ip();
        is_shared(ip) || !is_public(IpAddr::V4(ip)) || outside.is_some_and(|o| o != ip)
    });
    match (mapped, r.double_nat) {
        (Some(m), Some(false)) => {
            r.port_mapped = Some(SocketAddr::V4(m));
            r.published.push(SocketAddr::V4(m));
        }
        // Nothing opened: the outside address works if someone forwarded
        // the port by hand.
        (None, _) => {
            if let Some(ip) = outside {
                r.published.push(SocketAddr::from((ip, port)));
            }
        }
        _ => {}
    }
    r.published.truncate(MAX_ADDRS);
    r
}

/// The home's outside IPv4 address, asked again when something changed.
#[derive(Default)]
struct Outside {
    found: Option<(Ipv4Addr, Instant)>,
    /// The box's addresses and the router's mapping then.
    network: (Vec<SocketAddr>, Option<SocketAddrV4>),
}

impl Outside {
    async fn now(
        &mut self,
        addrs: &[SocketAddr],
        mapped: Option<SocketAddrV4>,
    ) -> Option<Ipv4Addr> {
        let network = (addrs.to_vec(), mapped);
        if let Some((ip, at)) = self.found
            && at.elapsed() < ASK_AGAIN
            && self.network == network
        {
            return Some(ip);
        }
        let ip = zoomriya_punch::outside().await;
        self.found = ip.map(|ip| (ip, Instant::now()));
        self.network = network;
        ip
    }
}

/// Keeps the box's reach up to date, for devices that ask and for Box
/// Desktop, until the task is dropped.
pub async fn keep(ctx: Arc<Ctx>, endpoint: Endpoint) {
    let mut outside = Outside::default();
    // The router's mapping for the box's port, for iroh's UDP.
    let ports = portmapper::Client::new(portmapper::Config::default());
    if let Some(p) = NonZeroU16::new(ctx.cfg.port) {
        ports.update_local_port(p);
    }
    loop {
        ports.procure_mapping();
        let mapped = *ports.watch_external_address().borrow();
        let addrs: Vec<SocketAddr> = endpoint.addr().ip_addrs().copied().collect();
        let seen = outside.now(&addrs, mapped).await;
        tracing::debug!(?addrs, ?mapped, outside = ?seen, "the box's addresses");
        let mut reach = plan(&addrs, &net::stable_ipv6(), mapped, seen, ctx.cfg.port);
        let needed = ctx.away.on() && reach.port_mapped.is_none();
        ctx.punch
            .send_if_modified(|n| std::mem::replace(n, needed) != needed);
        if needed {
            (reach.punch, reach.strict) = match *ctx.seen.borrow() {
                Some(Seen::At(a)) => (Some(SocketAddr::V4(a)), Some(false)),
                Some(Seen::Strict(_)) => (None, Some(true)),
                None => (None, None),
            };
        }
        if !ctx.away.on() {
            // Remote access is off: nothing to find from away.
            reach.published.clear();
        }
        if let Ok(mut r) = ctx.reach.lock() {
            *r = reach;
        }
        tokio::time::sleep(LOOK).await;
    }
}

#[cfg(test)]
mod tests {
    //! Public addresses from ordinary ranges: documentation ranges are
    //! not public, so they would be left out.
    use super::*;

    fn a(s: &str) -> SocketAddr {
        s.parse().expect("addr")
    }
    fn v4(s: &str) -> SocketAddrV4 {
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
        let r = plan(
            &addrs,
            &stable,
            Some(v4("81.2.69.142:61000")),
            Some(ip("81.2.69.142")),
            443,
        );
        assert_eq!(
            r.published,
            vec![a("[2a02:1810::7]:443"), a("81.2.69.142:61000")]
        );
        assert_eq!(r.port_mapped, Some(a("81.2.69.142:61000")));
        assert_eq!(r.double_nat, Some(false));
    }

    #[test]
    fn no_mapping_publishes_the_outside_address() {
        let r = plan(
            &[a("192.168.1.20:443")],
            &HashSet::new(),
            None,
            Some(ip("81.2.69.142")),
            443,
        );
        assert_eq!(r.published, vec![a("81.2.69.142:443")]);
        assert_eq!(r.double_nat, None);
    }

    #[test]
    fn a_second_nat_publishes_no_ipv4() {
        // The router's own outside address is private (a provider's CGNAT
        // on 10/8, as seen on a real home), or shared, or not what the
        // internet sees.
        for router in [
            "10.130.6.20:61000",
            "100.70.1.2:61000",
            "91.198.174.192:61000",
        ] {
            let r = plan(
                &[a("[2a02:1810::7]:443")],
                &HashSet::new(),
                Some(v4(router)),
                Some(ip("81.2.69.142")),
                443,
            );
            assert_eq!(r.double_nat, Some(true), "{router}");
            assert_eq!(r.port_mapped, None);
            assert_eq!(r.published, vec![a("[2a02:1810::7]:443")], "{router}");
        }
    }

    #[test]
    fn nothing_without_a_way_in() {
        let r = plan(
            &[a("192.168.1.20:443"), a("[fd00::20]:443")],
            &HashSet::new(),
            None,
            None,
            443,
        );
        assert!(r.published.is_empty());
    }
}
