//! The box on the public servers ([`zoomriya_meet`]): one connection to each,
//! for paired devices that want to connect ([`devices`]) and for guests'
//! browsers ([`crate::web_guests`]).
//!
//! The box's relay needs Tor on both sides. A network that blocks or slows
//! Tor would leave a device with no way to tell the box where it is, so it
//! says so here too, at the same time.
//!
//! | Step | What |
//! |---|---|
//! | 1 | The device leaves a sealed, signed offer with its addresses ([`zoomriya_keys::meet`]) |
//! | 2 | The box checks its device list, and opens its router for those addresses ([`zoomriya_punch::opening`]): the device's packets now get in |
//! | 3 | It answers with its own addresses, and the device connects as always, its link key checked |
//!
//! Behind a strict router that counts up, the box also says which ports that
//! router may have used for step 2 ([`zoomriya_punch::counter`]). A device
//! behind one says the same, once it has sent towards the box.
//!
//! The box listens only while remote access is on, and a device is paired or
//! a guest link is active.

use std::{
    collections::{HashSet, VecDeque},
    net::{SocketAddr, SocketAddrV4},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use iroh::{Endpoint, EndpointAddr, TransportAddr};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info, warn};
use zoomriya_keys::{
    PublicKey,
    meet::{Answer, Offer},
    secret::{MAX_ADDRS, day},
};
use zoomriya_proto::addrs::is_public;
use zoomriya_punch::{Seen, counter::Counter, opening};

use crate::daemon::Ctx;

/// How often the box looks whether it still has to listen.
const LOOK: Duration = Duration::from_secs(5);
/// How far another clock may be off, in seconds.
pub const CLOCK: u64 = 15 * 60;
/// Offers answered in a minute, at most.
const PER_MINUTE: usize = 40;
/// Offers remembered, so the copies from other servers are dropped.
const REMEMBERED: usize = 2048;
/// How long the box sends towards a device.
const KNOCK: Duration = Duration::from_secs(12);
/// When it starts to send all the way over IPv4: by then the device has sent
/// too, and its router lets the box's packets in ([`opening`]).
const ALL_THE_WAY: Duration = Duration::from_secs(3);
/// No device accepts this: the packets only open the box's router.
const KNOCK_ALPN: &[u8] = b"zoomriya/knock/1";

/// The box's connections to the public servers.
#[derive(Debug)]
pub struct Hub {
    /// Guests' topics, while a guest link is active.
    pub guests: watch::Sender<Vec<String>>,
    /// Everything that arrives, still sealed.
    pub got: broadcast::Sender<String>,
    /// What goes out, to every server ([`zoomriya_meet::event`]).
    pub out: broadcast::Sender<String>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            guests: watch::Sender::new(Vec::new()),
            got: broadcast::Sender::new(64),
            out: broadcast::Sender::new(64),
        }
    }
}

/// `topic` for yesterday, today and tomorrow: another clock, or midnight in
/// between.
pub fn three_days(topic: impl Fn(u64) -> String) -> Vec<String> {
    let today = day(crate::now());
    [today.saturating_sub(1), today, today + 1]
        .map(topic)
        .to_vec()
}

/// Stays on the public servers whenever somebody may ask for the box.
pub async fn keep(ctx: Arc<Ctx>) {
    let mut guests = ctx.meet.guests.subscribe();
    let topics = watch::Sender::new(Vec::new());
    let mut servers: Option<tokio::task::JoinSet<()>> = None;
    loop {
        let mut wanted = guests.borrow_and_update().clone();
        if ctx.away.on() && !ctx.devices.all().is_empty() {
            wanted.extend(three_days(|d| ctx.meet_secret.meet_topic(d)));
        }
        let any = !wanted.is_empty();
        topics.send_if_modified(|t| {
            let changed = *t != wanted;
            *t = wanted;
            changed
        });
        if any && servers.is_none() {
            match connect(&ctx, &topics) {
                Ok(s) => servers = Some(s),
                Err(e) => warn!("public servers: {e:#}"),
            }
        } else if !any && servers.take().is_some() {
            info!("off the public servers");
        }
        tokio::select! {
            () = tokio::time::sleep(LOOK) => {}
            r = guests.changed() => if r.is_err() { return },
        }
    }
}

fn connect(ctx: &Ctx, topics: &watch::Sender<Vec<String>>) -> Result<tokio::task::JoinSet<()>> {
    let tls = zoomriya_meet::tls()?;
    let (got, mut arrived) = mpsc::channel::<String>(64);
    let mut set = tokio::task::JoinSet::new();
    for server in &ctx.cfg.introducers {
        set.spawn(zoomriya_meet::keep(
            server.clone(),
            tls.clone(),
            topics.subscribe(),
            got.clone(),
            ctx.meet.out.clone(),
            ctx.guests.introducers.clone(),
        ));
    }
    let to = ctx.meet.got.clone();
    set.spawn(async move {
        while let Some(m) = arrived.recv().await {
            let _ = to.send(m);
        }
    });
    info!("on the public servers");
    Ok(set)
}

/// Answers paired devices that want to connect, until dropped.
pub async fn devices(ctx: Arc<Ctx>, ep: Endpoint) {
    let mut got = ctx.meet.got.subscribe();
    let mut gate = Gate::default();
    let mut knocks = tokio::task::JoinSet::new();
    let counter = Arc::new(Counter::default());
    loop {
        let sealed = match got.recv().await {
            Ok(s) => s,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        };
        while knocks.try_join_next().is_some() {}
        if !gate.new_offer(&sealed) {
            continue;
        }
        let Ok(offer) = Offer::open(&sealed, &ctx.meet_secret, &ctx.box_key.public()) else {
            continue;
        };
        let Some(device) = ctx.devices.by_link(&offer.device) else {
            debug!("an offer from a device that is not on the list");
            continue;
        };
        if !ctx.away.on() || offer.time.abs_diff(crate::now()) > CLOCK {
            info!(device = %device.name, "asked to connect, but its clock is off or remote access is");
            continue;
        }
        if !gate.room(Instant::now()) {
            warn!("too many devices asking at once");
            continue;
        }
        info!(
            device = %device.name,
            addresses = offer.addrs.len(),
            guessed = offer.guessed.len(),
            "asks to connect"
        );
        let (ctx, ep, counter) = (ctx.clone(), ep.clone(), counter.clone());
        knocks.spawn(async move {
            if let Err(e) = answer(&ctx, &ep, &counter, offer).await {
                warn!("answering {}: {e:#}", device.name);
            }
        });
    }
}

/// Sends towards the device, and tells it where the box is.
async fn answer(ctx: &Ctx, ep: &Endpoint, counter: &Counter, offer: Offer) -> Result<()> {
    let mut to = public(offer.addrs);
    // Behind a strict router, the one address the port is found for.
    let v4 = to.iter().find_map(|a| match a {
        SocketAddr::V4(a) => Some(*a),
        SocketAddr::V6(_) => None,
    });
    // Naming its ports, the device has opened its router for the box: nothing
    // the box sends there is unwanted.
    let expected = !offer.guessed.is_empty();
    to.extend(offer.guessed.into_iter().filter(|a| is_public(a.ip())));
    let (short, rest) = by_version(&to);
    let mut knocking = tokio::task::JoinSet::new();
    let strict = matches!(*ctx.seen.borrow(), Some(Seen::Strict(_)));
    let mut opened = false;
    let mut ports = match v4 {
        Some(v4) if strict => {
            let open = || opened = opening::open(ep, &short);
            counter.around(v4, open).await
        }
        _ => {
            opened = opening::open(ep, &short);
            Vec::new()
        }
    };
    if opened && !expected && !(strict && ports.is_empty()) {
        if !rest.is_empty() {
            knocking.spawn(knock(ep.clone(), offer.device, rest));
        }
        knocking.spawn(opening::keep_open(ep.clone(), short, KNOCK));
        let ep = ep.clone();
        knocking.spawn(async move {
            tokio::time::sleep(ALL_THE_WAY).await;
            knock(ep, offer.device, to).await;
        });
    } else if !to.is_empty() {
        // The device expects it, opening is not possible here, or our
        // provider's router is further away than the opening packets go: all
        // the way at once.
        let start = || {
            knocking.spawn(knock(ep.clone(), offer.device, to));
        };
        match v4 {
            Some(v4) if strict && ports.is_empty() => ports = counter.around(v4, start).await,
            _ => start(),
        }
    }
    let sealed = Answer {
        addrs: ours(ctx, ep),
        guessed: ports.into_iter().map(SocketAddr::V4).collect(),
    }
    .seal(&ctx.meet_secret, &offer.answer)?;
    let _ = ctx
        .meet
        .out
        .send(zoomriya_meet::event(&offer.answer, &sealed, crate::now())?);
    while knocking.join_next().await.is_some() {}
    Ok(())
}

/// The IPv4 addresses, and the others.
fn by_version(addrs: &[SocketAddr]) -> (Vec<SocketAddrV4>, Vec<SocketAddr>) {
    let mut v4 = Vec::new();
    let mut rest = Vec::new();
    for a in addrs {
        match a {
            SocketAddr::V4(a) => v4.push(*a),
            SocketAddr::V6(_) => rest.push(*a),
        }
    }
    (v4, rest)
}

fn public(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addrs.retain(|a| is_public(a.ip()));
    addrs.truncate(MAX_ADDRS);
    addrs
}

/// Where the box is now: its addresses that work from outside, and what
/// iroh knows.
fn ours(ctx: &Ctx, ep: &Endpoint) -> Vec<SocketAddr> {
    let mut all = ctx
        .reach
        .lock()
        .map(|r| r.published.clone())
        .unwrap_or_default();
    for a in ep.addr().addrs {
        if let TransportAddr::Ip(a) = a
            && !all.contains(&a)
        {
            all.push(a);
        }
    }
    public(all)
}

/// Sends towards the device for a while, so the router lets its packets in.
async fn knock(ep: Endpoint, device: PublicKey, to: Vec<SocketAddr>) {
    let to = EndpointAddr::from_parts(device, to.into_iter().map(TransportAddr::Ip));
    let _ = tokio::time::timeout(KNOCK, ep.connect(to, KNOCK_ALPN)).await;
}

/// Offers seen lately, and how many were answered in the last minute.
#[derive(Debug, Default)]
pub struct Gate {
    seen: HashSet<String>,
    order: VecDeque<String>,
    answered: VecDeque<Instant>,
}

impl Gate {
    /// Whether this offer is not a copy of one seen before.
    pub fn new_offer(&mut self, sealed: &str) -> bool {
        if !self.seen.insert(sealed.to_owned()) {
            return false;
        }
        self.order.push_back(sealed.to_owned());
        if self.order.len() > REMEMBERED
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
        true
    }

    /// Whether one more may be answered now; counts it if so.
    pub fn room(&mut self, now: Instant) -> bool {
        while self
            .answered
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
        {
            self.answered.pop_front();
        }
        let room = self.answered.len() < PER_MINUTE;
        if room {
            self.answered.push_back(now);
        }
        room
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_and_floods_stop_at_the_gate() {
        let mut g = Gate::default();
        assert!(g.new_offer("a"));
        assert!(!g.new_offer("a"));
        for n in 0..REMEMBERED {
            assert!(g.new_offer(&n.to_string()));
        }
        assert_eq!(g.seen.len(), REMEMBERED);
        let now = Instant::now();
        for _ in 0..PER_MINUTE {
            assert!(g.room(now));
        }
        assert!(!g.room(now));
        assert!(g.room(now + Duration::from_secs(61)));
    }
}
