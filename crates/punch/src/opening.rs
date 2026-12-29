//! Opening this side's router towards the other side, without the other
//! side's router noticing.
//!
//! A packet that reaches the other side's router before that side has sent
//! anything is unwanted there. Some routers, carriers' above all, answer such
//! a packet with "port unreachable" (ICMP), and on the way back that answer
//! makes our own router, or our provider's, drop the opening the packet just
//! made. The two sides then never meet, however often they try.
//!
//! So the first packets carry a low TTL: they pass our own routers, which
//! open, and end inside the network before they reach the other side's. Once
//! the other side sends, its packets find the opening.

use std::{net::SocketAddrV4, time::Duration};

use iroh::Endpoint;

/// Routers the opening packets pass: the home's, a second one in the home,
/// and the provider's shared one (CGNAT), usually among the first four. The
/// other side is mostly ten or more away.
#[cfg(any(target_os = "linux", target_os = "android"))]
const HOPS: u8 = 5;
/// How often they are repeated, so that the opening stays.
const AGAIN: Duration = Duration::from_millis(500);

/// Opens this side's router for `to`, from `ep`'s own port. `false` where
/// the system cannot do it (it needs Linux), or nothing was sent.
pub fn open(ep: &Endpoint, to: &[SocketAddrV4]) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let Some(port) = crate::ipv4_port(ep) else {
            return false;
        };
        match crate::share::send_short(port, to, HOPS) {
            Ok(sent) => sent > 0,
            Err(e) => {
                tracing::debug!("opening the router: {e:#}");
                false
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (ep, to);
        false
    }
}

/// Keeps it open for `time`.
pub async fn keep_open(ep: Endpoint, to: Vec<SocketAddrV4>, time: Duration) {
    let _ = tokio::time::timeout(time, async {
        let mut again = tokio::time::interval(AGAIN);
        loop {
            again.tick().await;
            open(&ep, &to);
        }
    })
    .await;
}
