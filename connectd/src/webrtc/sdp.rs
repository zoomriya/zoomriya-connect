//! Offers and answers: what the box tells a guest about its addresses.

use super::*;

/// Accepts an offer. The answer tells the box's public addresses; its
/// home-network address only to a guest who is behind the same router.
pub(super) fn answer(offer: &Offer, net: &Net, seen: Option<Seen>) -> Result<(Rtc, String)> {
    let mut rtc = RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .build(Instant::now());
    let home = net.v4_local();
    let public = match seen {
        Some(Seen::At(a)) => Some(SocketAddr::V4(a)),
        _ => None,
    };
    if let Some(home) = home {
        rtc.add_local_candidate(Candidate::host(home, "udp")?);
        if let Some(public) = public.filter(|p| *p != home) {
            rtc.add_local_candidate(Candidate::server_reflexive(public, home, "udp")?);
        }
    }
    if let Some((_, at)) = &net.v6 {
        rtc.add_local_candidate(Candidate::host(*at, "udp")?);
    }
    let at_home = behind_our_router(&offer.sdp, seen);
    let sdp = SdpOffer::from_sdp_string(&offer.sdp).context("the offer")?;
    let sdp = rtc
        .sdp_api()
        .accept_offer(sdp)
        .context("accepting the offer")?
        .to_sdp_string();
    let hidden = home.filter(|h| !at_home && !is_public(h.ip()));
    Ok((rtc, without(&sdp, hidden)))
}

/// Each candidate line's address in an SDP.
pub(super) fn candidate_address(line: &str) -> Option<IpAddr> {
    line.trim_start_matches("a=")
        .strip_prefix("candidate:")?
        .split_whitespace()
        .nth(4)?
        .parse()
        .ok()
}

/// Whether the guest comes from the same public IPv4 address as the box. Not
/// when the box does not know its own: then nobody learns its home address.
pub(super) fn behind_our_router(sdp: &str, seen: Option<Seen>) -> bool {
    let ours = match seen {
        Some(Seen::At(a)) => *a.ip(),
        Some(Seen::Strict(ip)) => ip,
        None => return false,
    };
    offers_address(sdp, IpAddr::V4(ours))
}

pub(super) fn offers_address(sdp: &str, ip: IpAddr) -> bool {
    sdp.lines().any(|l| candidate_address(l) == Some(ip))
}

/// The SDP without `hidden`: its candidate, and its mention as another's base.
pub(super) fn without(sdp: &str, hidden: Option<SocketAddr>) -> String {
    let Some(hidden) = hidden else {
        return sdp.to_owned();
    };
    let ip = hidden.ip().to_string();
    sdp.lines()
        .filter(|l| candidate_address(l) != Some(hidden.ip()))
        .map(|l| {
            let l = if l.contains("raddr") {
                l.replace(&format!("raddr {ip}"), "raddr 0.0.0.0")
                    .replace(&format!("rport {}", hidden.port()), "rport 9")
            } else {
                l.to_owned()
            };
            l + "\r\n"
        })
        .collect()
}
