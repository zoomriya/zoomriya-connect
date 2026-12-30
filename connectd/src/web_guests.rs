//! Guest links from anywhere, with no port opened and no domain: the guest's
//! browser opens the empty viewer page on our website, and its photos come
//! straight from the box ([`crate::webrtc`]).
//!
//! | Step | What |
//! |---|---|
//! | 1 | The link: the viewer page's address, then after `#` the box's guest key and the link's code. Browsers never send that part to a website |
//! | 2 | The guest's browser leaves a sealed offer on public servers ([`crate::meet`]), and the box a sealed answer |
//! | 3 | Both send to each other at once, and connect directly |
//! | 4 | Photos checks the code, as at the guests' port, and decides what the guest sees |
//!
//! The box listens only while remote access is on and a guest link is active.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full};
use serde_json::json;
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::{debug, info, warn};
use zoomriya_keys::guest::GuestKey;

use crate::{
    daemon::Ctx,
    meet::{self, CLOCK, Gate},
    webrtc,
};

/// How often Photos is asked whether any guest link is active.
const LOOK: Duration = Duration::from_secs(10);

/// The start of every guest link: the code follows.
pub fn link_start(page: &str, key: &GuestKey) -> String {
    format!("{page}#{}.", key.public_b64())
}

/// What Photos says about its guest links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Links {
    /// One that anyone could open now.
    active: bool,
    /// No link at all, not even one that is off or has expired and may come
    /// back.
    none: bool,
}

impl Links {
    fn read(v: &serde_json::Value) -> Self {
        Self {
            active: v["active"] == json!(true),
            // A Photos that does not say may have some.
            none: v["any"] == json!(false),
        }
    }
}

/// Asks Photos about its guest links.
async fn links(ctx: &Ctx) -> Result<Links> {
    let req = hyper::Request::get("/api/v1/guest/active")
        .header(hyper::header::HOST, "guests")
        .body(Full::default())?;
    let ask = async {
        let res = webrtc::request_on(&ctx.cfg.guests_socket, req).await?;
        anyhow::ensure!(res.status().is_success(), "Photos said {}", res.status());
        let body = res.into_body().collect().await?.to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body)?;
        Ok(Links::read(&v))
    };
    tokio::time::timeout(Duration::from_secs(5), ask)
        .await
        .context("Photos did not answer")?
}

/// Listens for guests whenever there is a link to open, until dropped.
pub async fn keep(ctx: Arc<Ctx>) {
    let mut serving: Option<tokio::task::JoinSet<()>> = None;
    let mut active = false;
    // Whether links may be out there with the guest key as it is.
    let mut key_used = true;
    loop {
        match links(&ctx).await {
            Ok(l) => {
                active = l.active;
                if !l.none {
                    key_used = true;
                } else if key_used {
                    match ctx.renew_guest_key() {
                        Ok(()) => key_used = false,
                        Err(e) => warn!("a new guest key: {e:#}"),
                    }
                }
            }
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

/// The guests' topics, taken off the public servers when dropped.
struct Topics<'a>(&'a Ctx);

impl Drop for Topics<'_> {
    fn drop(&mut self) {
        self.0.meet.guests.send_replace(Vec::new());
    }
}

async fn serve(ctx: &Arc<Ctx>) -> Result<()> {
    let key = &ctx.guest_key();
    // Off the servers' topics however this ends.
    let _topics = Topics(ctx);
    let mut got = ctx.meet.got.subscribe();
    let (offers, offers_rx) = mpsc::channel(16);
    let mut tasks = tokio::task::JoinSet::new();
    let webrtc = webrtc::run(ctx.cfg.guests_socket.clone(), offers_rx);
    tokio::pin!(webrtc);
    let mut gate = Gate::default();
    let mut new_day = tokio::time::interval(Duration::from_secs(300));
    loop {
        let sealed = tokio::select! {
            r = &mut webrtc => return r,
            _ = new_day.tick() => {
                ctx.meet.guests.send_if_modified(|t| {
                    let now = meet::topics(|d| key.topic(d));
                    let changed = *t != now;
                    *t = now;
                    changed
                });
                continue;
            }
            r = got.recv() => match r {
                Ok(s) => s,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => return Err(e.into()),
            },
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
        let out = ctx.meet.out.clone();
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
                .and_then(|a| zoomriya_meet::event(&opened.topic, &a, crate::now()));
            match sealed {
                Ok(m) => {
                    let _ = out.send(m);
                }
                Err(e) => debug!("a guest's answer: {e:#}"),
            }
        });
        while tasks.try_join_next().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_changes_only_when_no_link_is_left() {
        let read = |v| Links::read(&v);
        assert!(read(json!({ "active": false, "any": false })).none);
        assert!(!read(json!({ "active": false, "any": true })).none);
        assert!(!read(json!({ "active": false })).none, "an earlier Photos");
        let dir = tempfile::tempdir().expect("dir");
        let open = || {
            Ctx::open(crate::config::Config {
                data_dir: dir.path().into(),
                ..Default::default()
            })
            .expect("ctx")
        };
        let ctx = open();
        let before = ctx.guest_key().public_b64();
        ctx.renew_guest_key().expect("renewed");
        let after = ctx.guest_key().public_b64();
        assert_ne!(before, after);
        assert_eq!(open().guest_key().public_b64(), after, "kept");
    }

    #[test]
    fn a_link_keeps_its_secret_from_the_website() {
        let key = GuestKey::from_bytes([7; 32]);
        let l = link_start("https://guest.zoomriya.app/", &key);
        let (site, secret) = l.split_once('#').expect("#");
        assert_eq!(site, "https://guest.zoomriya.app/");
        assert_eq!(secret, format!("{}.", key.public_b64()));
    }
}
