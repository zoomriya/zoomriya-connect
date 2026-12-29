//! Who tells us our public address: public STUN servers.

use std::{
    net::{IpAddr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use zoomriya_proto::addrs::is_public;

/// Each run by another company, so that no single one decides. Checked
/// 29 December 2026. Two are on ports 80 and 443, for networks that let
/// little else out.
pub const STUN: [&str; 8] = [
    "stun.cloudflare.com:3478",
    "stun.l.google.com:19302",
    "global.stun.twilio.com:3478",
    "stun.telnyx.com:3478",
    "stun.nextcloud.com:443",
    "stun.relay.metered.ca:80",
    "stun.sipgate.net:3478",
    "stun.1und1.de:3478",
];
/// A name that takes longer to look up is left out.
const NAMES: Duration = Duration::from_secs(3);

/// The addresses of [`STUN`]. Never one on the home network, whatever a name
/// server says.
pub async fn known() -> Vec<SocketAddrV4> {
    let mut found = look_up(&STUN.map(String::from)).await;
    found.retain(|a| is_public(IpAddr::V4(*a.ip())));
    found
}

/// Looks `names` up, all at once. One address each, and none twice: one vote
/// each.
pub(crate) async fn look_up(names: &[String]) -> Vec<SocketAddrV4> {
    let mut looking = tokio::task::JoinSet::new();
    for name in names.iter().cloned() {
        looking.spawn(async move {
            let found = tokio::time::timeout(NAMES, tokio::net::lookup_host(name)).await;
            found.ok()?.ok()?.find_map(|a| match a {
                SocketAddr::V4(at) => Some(at),
                SocketAddr::V6(_) => None,
            })
        });
    }
    let mut out = Vec::new();
    while let Some(r) = looking.join_next().await {
        if let Some(at) = r.ok().flatten()
            && !out.contains(&at)
        {
            out.push(at);
        }
    }
    out
}
