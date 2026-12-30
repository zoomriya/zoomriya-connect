//! The guests' sockets, and the box's own addresses.

use super::*;

/// The box's own addresses, and its sockets.
pub(super) struct Net {
    pub(super) v4: UdpSocket,
    pub(super) v4_port: u16,
    /// The box's address on the home network.
    pub(super) home: Option<Ipv4Addr>,
    /// Bound to a lasting address, so packets leave from the one we tell.
    pub(super) v6: Option<(UdpSocket, SocketAddr)>,
    pub(super) looked: Instant,
}

impl Net {
    pub(super) async fn new() -> Result<Self> {
        let v4 = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        let v4_port = v4.local_addr()?.port();
        let mut n = Self {
            v4,
            v4_port,
            home: None,
            v6: None,
            looked: Instant::now(),
        };
        n.look().await;
        Ok(n)
    }

    pub(super) async fn look(&mut self) {
        self.looked = Instant::now();
        self.home = towards_the_internet();
        let mut lasting: Vec<Ipv6Addr> = crate::net::stable_ipv6()
            .into_iter()
            .filter(|a| is_public(IpAddr::V6(*a)))
            .collect();
        lasting.sort();
        if self
            .v6
            .as_ref()
            .is_some_and(|(_, a)| lasting.iter().any(|l| IpAddr::V6(*l) == a.ip()))
        {
            return;
        }
        self.v6 = None;
        for a in lasting {
            if let Ok(s) = UdpSocket::bind((a, 0)).await
                && let Ok(at) = s.local_addr()
            {
                self.v6 = Some((s, at));
                break;
            }
        }
    }

    pub(super) fn v4_local(&self) -> Option<SocketAddr> {
        self.home.map(|h| SocketAddr::from((h, self.v4_port)))
    }

    pub(super) async fn send(&self, to: SocketAddr, bytes: &[u8]) {
        let r = match (&self.v6, to) {
            (Some((s, _)), SocketAddr::V6(_)) => s.send_to(bytes, to).await,
            (None, SocketAddr::V6(_)) => return,
            (_, SocketAddr::V4(_)) => self.v4.send_to(bytes, to).await,
        };
        if let Err(e) = r {
            debug!(%to, "guests' socket: {e}");
        }
    }
}

/// The address the box uses towards the internet. Sends nothing.
pub(super) fn towards_the_internet() -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(a) if !a.is_unspecified() && !a.is_loopback() => Some(a),
        _ => None,
    }
}

pub(super) async fn from_v6(
    v6: &Option<(UdpSocket, SocketAddr)>,
    buf: &mut [u8],
) -> (usize, SocketAddr) {
    match v6 {
        Some((s, _)) => loop {
            if let Ok(r) = s.recv_from(buf).await {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        },
        None => std::future::pending().await,
    }
}
