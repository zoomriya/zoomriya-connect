//! Guest links from anywhere, with no port opened and no domain: the guest's
//! browser opens the empty viewer page on our website, and its photos come
//! straight from the box ([`crate::webrtc`]).
//!
//! | Step | What |
//! |---|---|
//! | 1 | The link: the viewer page's address, then after `#` the box's guest key and the link's code. Browsers never send that part to a website |
//! | 2 | The guest's browser leaves a sealed offer on public servers ([`crate::nostr`]), and the box a sealed answer |
//! | 3 | Both send to each other at once, and connect directly |
//! | 4 | Photos checks the code, as at the guests' port, and decides what the guest sees |
//!
//! The box listens only while remote access is on and a guest link is active.

use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full};
use serde_json::json;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use zoomriya_keys::{guest::GuestKey, record::day};

use crate::{daemon::Ctx, nostr, webrtc};

/// How often Photos is asked whether any guest link is active.
const LOOK: Duration = Duration::from_secs(10);
/// How far a guest's clock may be off, in seconds.
const CLOCK: u64 = 15 * 60;
/// Offers answered in a minute, at most.
const PER_MINUTE: usize = 40;
/// Offers remembered, so the copies from other servers are dropped.
const REMEMBERED: usize = 2048;

/// The start of every guest link: the code follows.
pub fn link_start(page: &str, key: &GuestKey) -> String {
    format!("{page}#{}.", key.public_b64())
}

/// Whether Photos has a guest link anyone could open now.
async fn any_active(ctx: &Ctx) -> Result<bool> {
    let req = hyper::Request::get("/api/v1/guest/active")
        .header(hyper::header::HOST, "guests")
        .body(Full::default())?;
    let ask = async {
        let res = webrtc::request_on(&ctx.cfg.guests_socket, req).await?;
        anyhow::ensure!(res.status().is_success(), "Photos said {}", res.status());
        let body = res.into_body().collect().await?.to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body)?;
        Ok(v["active"] == json!(true))
    };
    tokio::time::timeout(Duration::from_secs(5), ask)
        .await
        .context("Photos did not answer")?
}

/// Listens for guests whenever there is a link to open, until dropped.
pub async fn keep(ctx: Arc<Ctx>) {
    let mut serving: Option<tokio::task::JoinSet<()>> = None;
    let mut active = false;
    loop {
        match any_active(&ctx).await {
            Ok(a) => active = a,
            // Photos restarting is no reason to cut guests off.
            Err(e) => debug!("guest links: {e:#}"),
        }
        let wanted = active && ctx.away.on();
        if serving
            .as_mut()
            .is_some_and(|s| s.try_join_next().is_some())
        {
            serving = None;
        }
        if wanted && serving.is_none() {
            let mut set = tokio::task::JoinSet::new();
            let ctx = ctx.clone();
            set.spawn(async move {
                if let Err(e) = serve(&ctx).await {
                    warn!("guests: {e:#}");
                }
            });
            info!("listening for guests");
            serving = Some(set);
        } else if !wanted && serving.take().is_some() {
            info!("no longer listening for guests");
        }
        ctx.guests.listening(serving.is_some());
        tokio::time::sleep(LOOK).await;
    }
}

fn topics(key: &GuestKey) -> Vec<String> {
    let today = day(crate::now());
    // A guest's clock, or midnight in between.
    [today.saturating_sub(1), today, today + 1]
        .map(|d| key.topic(d))
        .to_vec()
}

/// Offers seen lately, and how many were answered in the last minute.
#[derive(Default)]
struct Gate {
    seen: HashSet<String>,
    order: VecDeque<String>,
    answered: VecDeque<Instant>,
}

impl Gate {
    fn new_offer(&mut self, sealed: &str) -> bool {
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

    fn room(&mut self, now: Instant) -> bool {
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

async fn serve(ctx: &Arc<Ctx>) -> Result<()> {
    let key = &ctx.guest_key;
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = Arc::new(
        rustls::ClientConfig::builder_with_provider(iroh_relay::tls::default_provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let (topics_tx, topics_rx) = watch::channel(topics(key));
    let (got_tx, mut got) = mpsc::channel::<String>(64);
    let (out, _) = broadcast::channel::<String>(64);
    // Dropping these stops them.
    let mut tasks = tokio::task::JoinSet::new();
    for server in &ctx.cfg.introducers {
        tasks.spawn(nostr::keep(
            server.clone(),
            tls.clone(),
            topics_rx.clone(),
            got_tx.clone(),
            out.clone(),
            ctx.guests.introducers.clone(),
        ));
    }
    let (offers, offers_rx) = mpsc::channel(16);
    let webrtc = webrtc::run(ctx.cfg.guests_socket.clone(), offers_rx);
    tokio::pin!(webrtc);
    let mut gate = Gate::default();
    let mut new_day = tokio::time::interval(Duration::from_secs(300));
    loop {
        let sealed = tokio::select! {
            r = &mut webrtc => return r,
            _ = new_day.tick() => {
                topics_tx.send_if_modified(|t| {
                    let now = topics(key);
                    let changed = *t != now;
                    *t = now;
                    changed
                });
                continue;
            }
            Some(s) = got.recv() => s,
        };
        if !gate.new_offer(&sealed) {
            continue;
        }
        let Some(opened) = key.open(&sealed) else {
            continue;
        };
        let Ok(offer) = serde_json::from_slice::<webrtc::Offer>(&opened.message) else {
            continue;
        };
        if offer.time.abs_diff(crate::now()) > CLOCK {
            debug!("a guest's offer is too old, or their clock is off");
            continue;
        }
        if !gate.room(Instant::now()) {
            debug!("too many guests at once");
            continue;
        }
        let (reply, answer) = oneshot::channel();
        if offers.try_send(webrtc::New { offer, reply }).is_err() {
            continue;
        }
        let out = out.clone();
        tasks.spawn(async move {
            let body = match answer.await {
                Ok(Ok(sdp)) => json!({ "sdp": sdp }),
                Ok(Err(e)) => {
                    debug!("a guest's offer: {e:#}");
                    json!({ "error": "busy" })
                }
                Err(_) => return,
            };
            let sealed = opened
                .answer(body.to_string().as_bytes())
                .map_err(anyhow::Error::from)
                .and_then(|a| nostr::message(&opened.topic, &a, crate::now()));
            match sealed {
                Ok(m) => {
                    let _ = out.send(json!(["EVENT", m]).to_string());
                }
                Err(e) => debug!("a guest's answer: {e:#}"),
            }
        });
        // Finished answers; the servers' tasks never finish.
        while tasks.try_join_next().is_some() {}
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

    #[test]
    fn a_link_keeps_its_secret_from_the_website() {
        let key = GuestKey::from_bytes([7; 32]);
        let l = link_start("https://zoomriya.com/view/", &key);
        let (site, secret) = l.split_once('#').expect("#");
        assert_eq!(site, "https://zoomriya.com/view/");
        assert_eq!(secret, format!("{}.", key.public_b64()));
    }
}
