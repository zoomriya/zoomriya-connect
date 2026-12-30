//! Guests' browsers, over WebRTC: the box answers their offers, both sides
//! punch, and each request on the data channel goes to the gateway's
//! guests-only socket. Photos never pass through anything else.
//!
//! | Frame | Direction | What |
//! |---|---|---|
//! | Text, [`Request`] | To the box | One request |
//! | Text, [`Head`] | To the guest | Its answer's status, type and length |
//! | Binary: request number (4 bytes), 0, bytes | To the guest | Part of the answer |
//! | Binary: request number (4 bytes), 1 | To the guest | The answer is complete |
//!
//! Guests are strangers: only the guest API's addresses pass, with nothing of
//! theirs but a short JSON body and their browser's name.

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde::{Deserialize, Serialize};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig,
    change::SdpOffer,
    channel::ChannelId,
    net::{Protocol, Receive},
};
use tokio::{
    net::UdpSocket,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
};
use tracing::{debug, info};
use zoomriya_proto::addrs::is_public;
use zoomriya_punch::{Seen, own::Own};

mod forward;
mod sdp;
mod session;
mod sockets;
#[cfg(test)]
mod tests;

pub use forward::request_on;
use forward::{Request, Up, What, allowed, forward};
use sdp::answer;
use session::{Session, event, make_room};
use sockets::{Net, from_v6};

/// The data channel's name.
pub const CHANNEL: &str = "zoomriya-guest";
/// The only addresses a guest may ask for.
const ALLOWED: &str = "/api/v1/guest/";
/// Most guests at once.
const MAX_SESSIONS: usize = 24;
/// Most requests one guest may have waiting.
const MAX_REQUESTS: usize = 32;
/// The largest request body: a code or a page count.
const MAX_BODY: usize = 4 * 1024;
/// The size of an answer's parts.
const CHUNK: usize = 16 * 1024;
/// Bytes of answers one guest may have waiting: a guest who reads slowly, or
/// not at all, holds up only their own.
const ROOM: usize = 1 << 20;
/// What the smallest part counts for, so that many tiny ones are not free.
const LEAST: usize = 1024;
/// Frames waiting for a guest who asks and asks but reads nothing: they go.
const MAX_WAITING: usize = 2 * ROOM / LEAST;
/// The data channel's "buffer low" mark.
const LOW_MARK: usize = 256 << 10;
/// A connection that does not come up in this time goes.
const COME_UP: Duration = Duration::from_secs(45);
/// How long a guest may stay connected without a link that opens.
const PROVE: Duration = Duration::from_secs(30);
/// How long an offer waits for the box to learn its public address.
const LEARN: Duration = Duration::from_secs(4);

/// An offer, once opened.
#[derive(Debug, Deserialize)]
pub struct Offer {
    /// When it was made, in seconds since 1970.
    pub time: u64,
    /// WebRTC's offer.
    pub sdp: String,
    /// The browser's name (its user agent), for the owner's list of visits.
    #[serde(default)]
    pub agent: String,
}

/// An offer to answer, and where the answer goes.
pub struct New {
    /// The offer.
    pub offer: Offer,
    /// WebRTC's answer.
    pub reply: oneshot::Sender<Result<String>>,
}

/// Answers guests until dropped. `target`: the gateway's guests-only socket.
pub async fn run(target: PathBuf, offers: mpsc::Receiver<New>) -> Result<()> {
    let own = Own::public();
    serve(target, offers, own).await
}

async fn serve(target: PathBuf, mut offers: mpsc::Receiver<New>, mut own: Own) -> Result<()> {
    let mut net = Net::new().await?;
    let (up_tx, mut up_rx) = mpsc::channel::<Up>(64);
    let target: Arc<PathBuf> = Arc::new(target);
    let mut sessions: Vec<Session> = Vec::new();
    let mut waiting: Vec<(Instant, New)> = Vec::new();
    let mut next_key = 1u64;
    let (mut buf4, mut buf6) = (vec![0u8; 2048], vec![0u8; 2048]);
    loop {
        if net.looked.elapsed() > Duration::from_secs(60) && sessions.is_empty() {
            net.look().await;
        }
        let now = Instant::now();
        let (questions, mut wake) = own.poll(now, net.v4_port);
        for (to, q) in questions {
            net.send(SocketAddr::V4(to), &q).await;
        }
        wake = wake.min(now + Duration::from_secs(1));

        // Offers wait for the box's first look at its address.
        let mut later = Vec::new();
        for (since, new) in waiting.drain(..) {
            if !own.looked() && since.elapsed() < LEARN {
                wake = wake.min(since + LEARN);
                later.push((since, new));
                continue;
            }
            let r = answer(&new.offer, &net, own.seen()).and_then(|a| {
                anyhow::ensure!(make_room(&mut sessions), "too many guests");
                Ok(a)
            });
            let _ = new.reply.send(r.map(|(rtc, sdp)| {
                info!("a guest is connecting");
                sessions.push(Session::new(next_key, rtc, new.offer.agent));
                next_key += 1;
                sdp
            }));
        }
        waiting = later;

        for s in &mut sessions {
            s.flush();
            if !s.queue.is_empty() {
                wake = wake.min(Instant::now() + Duration::from_millis(5));
            }
            while s.alive {
                match s.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        wake = wake.min(t);
                        break;
                    }
                    Ok(Output::Transmit(t)) => net.send(t.destination, &t.contents).await,
                    Ok(Output::Event(e)) => event(s, e, &target, &up_tx),
                    Err(e) => {
                        debug!("guest: {e}");
                        s.alive = false;
                    }
                }
            }
            if s.channel.is_none() && s.started.elapsed() > COME_UP {
                debug!("a guest did not get through");
                s.alive = false;
            }
            if s.outstayed(Instant::now()) {
                debug!("a guest has no link that opens");
                s.alive = false;
            }
        }
        sessions.retain(|s| {
            if !s.alive && s.channel.is_some() {
                info!("a guest left");
            }
            s.alive
        });

        let (from, local, packet) = tokio::select! {
            got = net.v4.recv_from(&mut buf4) => match got {
                Ok((n, from)) => (from, net.v4_local(), &buf4[..n]),
                // An earlier packet's failure: not this socket's end.
                Err(_) => continue,
            },
            (n, from) = from_v6(&net.v6, &mut buf6) => {
                (from, net.v6.as_ref().map(|v| v.1), &buf6[..n])
            }
            Some(new) = offers.recv() => {
                waiting.push((Instant::now(), new));
                continue;
            }
            Some(up) = up_rx.recv() => {
                if let Some(s) = sessions.iter_mut().find(|s| s.key == up.session) {
                    s.deliver(up);
                }
                continue;
            }
            () = tokio::time::sleep_until(wake.into()) => {
                let now = Instant::now();
                for s in &mut sessions {
                    if s.rtc.handle_input(Input::Timeout(now)).is_err() {
                        s.alive = false;
                    }
                }
                continue;
            }
        };
        if own.receive(from, packet, net.v4_port) {
            continue;
        }
        let (Some(destination), Ok(contents)) = (local, packet.try_into()) else {
            continue;
        };
        let input = Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source: from,
                destination,
                contents,
            },
        );
        if let Some(s) = sessions.iter_mut().find(|s| s.rtc.accepts(&input)) {
            s.peer = Some(from);
            if let Err(e) = s.rtc.handle_input(input) {
                debug!("guest: {e}");
                s.alive = false;
            }
        }
    }
}
