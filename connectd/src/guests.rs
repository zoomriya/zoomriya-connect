//! Guests: they have only a browser, and get only
//! Photos' album viewer, which the apps' gateway serves on its own site.
//!
//! | Way in | When | How |
//! |---|---|---|
//! | The door, `https://share.home.<domain>:8443` | The family has its own name | connectd asks the router (UPnP) to open TCP 8443 to the box; over IPv6 the router's firewall must let it in |
//! | The viewer page, `https://guest.zoomriya.app/#…` | Remote access is on | The photos come straight from the box, over WebRTC ([`crate::web_guests`]) |
//! | Otherwise | Always | Guest links work at home |
//!
//! The box's firewall opens TCP 8443 only while `guest-door` is there, which
//! connectd keeps while the family has its own name and remote access is on.
//!
//! The door is checked from outside, through Tor, as a stranger would see
//! it: the viewer answers, and nothing else does.
//!
//! The door's address, once it works, goes to `guests.json` beside the web
//! servers' sockets (group zoomriya-link), which the gateway serves to the
//! family's pages for Photos' links.

use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, info, warn};
use zoomriya_tor::Tor;

use crate::daemon::Ctx;

/// The door's port, inside and out: the name's IPv4 and IPv6 addresses
/// share it.
pub const DOOR_PORT: u16 = 8443;
/// How long the router keeps the door open; renewed well before.
const LEASE: u32 = 3600;
/// How often the door is looked at.
const LOOK: Duration = Duration::from_secs(20 * 60);
/// How long a check through Tor may take.
const CHECK: Duration = Duration::from_secs(90);

/// What Box Desktop shows about guests.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GuestsStatus {
    /// The door's address, when the family has its own name.
    pub door: Option<String>,
    /// The router opened TCP 8443 for the box.
    pub door_mapped: bool,
    /// From outside, through Tor: the viewer answers.
    pub door_reachable: Option<bool>,
    /// From outside: only the viewer answers.
    pub door_only_viewer: Option<bool>,
    /// When it was last checked from outside.
    pub checked_at: Option<u64>,
    /// What went wrong last.
    pub problem: Option<String>,
    /// Guests can come in through the viewer page: a link is active and the
    /// box listens.
    pub web_listening: bool,
    /// Public servers connected that introduce guests to the box.
    pub web_introducers: usize,
}

/// Guests' state, shared with the API.
#[derive(Debug)]
pub struct Guests {
    status: Mutex<GuestsStatus>,
    /// How many of the servers that introduce guests are connected.
    pub introducers: tokio::sync::watch::Sender<usize>,
    /// Remote access or the family's own name changed.
    wake: tokio::sync::Notify,
}

impl Default for Guests {
    fn default() -> Self {
        Self {
            status: Mutex::default(),
            introducers: tokio::sync::watch::Sender::new(0),
            wake: tokio::sync::Notify::new(),
        }
    }
}

impl Guests {
    /// What Box Desktop shows.
    pub fn status(&self) -> GuestsStatus {
        let mut s = self.status.lock().map(|s| s.clone()).unwrap_or_default();
        s.web_introducers = *self.introducers.borrow();
        s
    }

    /// Remote access or the family's own name was turned on or off: the door
    /// follows at once.
    pub fn look_again(&self) {
        self.wake.notify_one();
    }

    /// Whether the box listens for guests of the viewer page.
    pub fn listening(&self, on: bool) {
        self.update(|s| s.web_listening = on);
    }

    fn update(&self, f: impl FnOnce(&mut GuestsStatus)) {
        if let Ok(mut s) = self.status.lock() {
            f(&mut s);
        }
    }
}

/// What Photos reads to make guest links.
#[derive(Debug, Serialize, PartialEq, Eq)]
struct ForPhotos {
    door: Option<String>,
    /// The start of links that work from anywhere; the code follows.
    web: Option<String>,
}

/// Writes `guests.json` for the gateway's group to read, whole or not at all.
fn write_for_photos(file: &Path, f: &ForPhotos) -> Result<()> {
    let tmp = file.with_extension("new");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o640);
        }
        let mut out = opts
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        // The service's umask (0077) would take the group's reading away.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(std::fs::Permissions::from_mode(0o640))?;
        }
        std::io::Write::write_all(&mut out, &serde_json::to_vec(f)?)?;
    }
    std::fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))
}

/// The box's own address towards the router.
fn local_towards(router: SocketAddr) -> Result<IpAddr> {
    let s = std::net::UdpSocket::bind(("0.0.0.0", 0))?;
    s.connect(router)?;
    Ok(s.local_addr()?.ip())
}

fn search_options() -> igd_next::SearchOptions {
    let mut o = igd_next::SearchOptions::default();
    o.timeout = Some(Duration::from_secs(5));
    o
}

/// Asks the router to open the door.
async fn open_door() -> Result<()> {
    use igd_next::{PortMappingProtocol, aio::tokio::search_gateway};
    let gw = search_gateway(search_options())
        .await
        .context("no router answered for opening ports (UPnP)")?;
    let local = local_towards(gw.addr)?;
    gw.add_port(
        PortMappingProtocol::TCP,
        DOOR_PORT,
        SocketAddr::new(local, DOOR_PORT),
        LEASE,
        "ZOOMRIYA guests",
    )
    .await
    .context("the router refused to open the guests' port")?;
    Ok(())
}

async fn close_door() {
    use igd_next::{PortMappingProtocol, aio::tokio::search_gateway};
    if let Ok(gw) = search_gateway(search_options()).await {
        let _ = gw.remove_port(PortMappingProtocol::TCP, DOOR_PORT).await;
    }
}

/// The status code `path` gets at `host`:`port`, through Tor, over HTTPS
/// checked against the public authorities.
async fn status_through_tor(tor: &Tor, host: &str, port: u16, path: &str) -> Result<u16> {
    use std::sync::Arc as A;
    let stream = tor.connect(host, port).await?;
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(iroh_relay::tls::default_provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string())?;
    let mut tls = tokio_rustls::TlsConnector::from(A::new(cfg))
        .connect(name, stream)
        .await
        .context("the door's certificate")?;
    tls.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .await?;
    let mut head = [0u8; 12];
    tls.read_exact(&mut head).await?;
    let line = String::from_utf8_lossy(&head);
    line.get(9..12)
        .and_then(|c| c.parse().ok())
        .context("not an HTTP answer")
}

/// Checks the door as a stranger: the viewer answers, a family page does not.
async fn check_from_outside(tor: &Tor, host: &str) -> (Option<bool>, Option<bool>) {
    let viewer = tokio::time::timeout(
        CHECK,
        status_through_tor(tor, host, DOOR_PORT, "/photos/view/check"),
    )
    .await;
    let reachable = match viewer {
        Ok(Ok(code)) => Some(code == 200),
        Ok(Err(e)) => {
            debug!("the door from outside: {e:#}");
            Some(false)
        }
        Err(_) => Some(false),
    };
    if reachable != Some(true) {
        return (reachable, None);
    }
    let family = tokio::time::timeout(
        CHECK,
        status_through_tor(tor, host, DOOR_PORT, "/id/api/v1/users/me"),
    )
    .await;
    let only_viewer = match family {
        Ok(Ok(code)) => Some(code == 404),
        _ => None,
    };
    (reachable, only_viewer)
}

/// Tells the box's firewall whether the guests' port should be open: the file
/// is there, or it is not. connectd has no rights over the firewall itself.
fn tell_firewall(file: &Path, open: bool) -> Result<()> {
    if open {
        if !file.exists() {
            std::fs::write(file, b"").with_context(|| format!("writing {}", file.display()))?;
        }
        return Ok(());
    }
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", file.display()))
        }
        _ => Ok(()),
    }
}

/// Asks the router for the port, and checks the door from outside.
async fn look(ctx: &Ctx, tor: Option<&Tor>, share: &str) {
    match open_door().await {
        Ok(()) => {
            if !ctx.guests.status().door_mapped {
                info!("the guests' door is open");
            }
            ctx.guests.update(|s| {
                s.door_mapped = true;
                s.problem = None;
            });
        }
        Err(e) => {
            debug!("the guests' door: {e:#}");
            ctx.guests.update(|s| {
                s.door_mapped = false;
                s.problem = Some(format!("{e:#}"));
            });
        }
    }
    // A certificate is needed before strangers can be shown anything.
    if let Some(tor) = tor
        && ctx.names.status().certificate_days.is_some()
    {
        let (reachable, only_viewer) = check_from_outside(tor, share).await;
        if only_viewer == Some(false) {
            warn!("from outside, more than the album viewer answers at the guests' door");
        }
        ctx.guests.update(|s| {
            s.door_reachable = reachable;
            s.door_only_viewer = only_viewer;
            s.checked_at = Some(crate::now());
        });
    }
}

/// Keeps the door and `guests.json` current, until stopped. Turning remote
/// access or the family's own name on or off takes effect at once
/// ([`Guests::look_again`]), even in the middle of a check.
pub async fn keep(ctx: Arc<Ctx>, tor: Option<Tor>) {
    let file = ctx.cfg.guests_file.clone();
    let mut last: Option<ForPhotos> = None;
    // The router may have the port open for the box.
    let mut asked = false;
    let mut checked_name = None;
    loop {
        // One value for the whole turn: nobody's name while the door is shut.
        let share = ctx
            .names
            .settings()
            .filter(|_| ctx.away.on())
            .map(|n| n.share());
        if let Err(e) = tell_firewall(&ctx.cfg.guest_door_file, share.is_some()) {
            warn!("the guests' port in the firewall: {e:#}");
        }
        // What an earlier check found says nothing about another name.
        if checked_name != share {
            ctx.guests.update(|s| {
                s.door_mapped = false;
                s.door_reachable = None;
                s.door_only_viewer = None;
                s.problem = None;
            });
            checked_name.clone_from(&share);
        }
        let mut changed = false;
        if let Some(share) = &share {
            asked = true;
            changed = tokio::select! {
                () = look(&ctx, tor.as_ref(), share) => false,
                () = ctx.guests.wake.notified() => true,
            };
        }
        if changed {
            continue;
        }
        let door = share.map(|s| format!("https://{s}:{DOOR_PORT}"));
        ctx.guests.update(|s| s.door.clone_from(&door));
        let shut = door.is_none();
        let reachable = ctx.guests.status().door_reachable == Some(true);
        let now = ForPhotos {
            door: door.filter(|_| reachable),
            web: ctx
                .away
                .on()
                .then(|| crate::web_guests::link_start(&ctx.cfg.guest_page, &ctx.guest_key)),
        };
        if last.as_ref() != Some(&now) {
            match write_for_photos(&file, &now) {
                Ok(()) => last = Some(now),
                Err(e) => debug!("{e:#}"),
            }
        }
        // A router that does not answer takes seconds: a switch turned again
        // meanwhile goes first, and the router is asked again later.
        if shut && asked {
            tokio::select! {
                () = close_door() => {}
                () = ctx.guests.wake.notified() => continue,
            }
            asked = false;
            info!("the guests' door is closed");
        }
        tokio::select! {
            () = tokio::time::sleep(LOOK) => {}
            () = ctx.guests.wake.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_reads_the_links_and_the_gateway_may_too() {
        let dir = tempfile::tempdir().expect("dir");
        let f = dir.path().join("guests.json");
        let g = ForPhotos {
            door: Some("https://share.home.smith.ca:8443".into()),
            web: Some("https://guest.zoomriya.app/#key.".into()),
        };
        write_for_photos(&f, &g).expect("write");
        let back: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&f).expect("read")).expect("json");
        assert_eq!(back["door"], "https://share.home.smith.ca:8443");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&f).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
        }
    }

    #[test]
    fn the_firewall_is_told_open_and_shut() {
        let dir = tempfile::tempdir().expect("dir");
        let f = dir.path().join("guest-door");
        tell_firewall(&f, false).expect("shut already");
        tell_firewall(&f, true).expect("open");
        tell_firewall(&f, true).expect("still open");
        assert!(f.exists());
        tell_firewall(&f, false).expect("shut");
        assert!(!f.exists());
    }

    /// Without the family's own name there is no door; with it the door
    /// follows, and turning remote access off shuts it at once.
    #[tokio::test]
    async fn the_door_follows_the_switches_at_once() {
        let dir = tempfile::tempdir().expect("dir");
        let door = dir.path().join("guest-door");
        let ctx = Arc::new(
            Ctx::open(crate::config::Config {
                data_dir: dir.path().join("data"),
                guests_file: dir.path().join("guests.json"),
                guest_door_file: door.clone(),
                ..Default::default()
            })
            .expect("ctx"),
        );
        let becomes = async |there: bool| {
            for _ in 0..100 {
                if door.exists() == there {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        };
        let keeping = tokio::spawn(keep(ctx.clone(), None));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!door.exists(), "no name, no door");
        ctx.names
            .set(Some(crate::names::tests::settings()))
            .expect("name");
        ctx.guests.look_again();
        assert!(becomes(true).await, "a name opens it");
        ctx.away.set(false).expect("off");
        ctx.guests.look_again();
        assert!(becomes(false).await, "off shuts it");
        ctx.away.set(true).expect("on");
        ctx.guests.look_again();
        assert!(becomes(true).await, "on opens it again");
        ctx.names.set(None).expect("no name");
        ctx.guests.look_again();
        assert!(becomes(false).await, "no name shuts it");
        keeping.abort();
    }

    #[test]
    fn the_box_address_towards_the_router() {
        let ip = local_towards("127.0.0.1:1900".parse().expect("addr")).expect("local");
        assert!(ip.is_loopback());
    }
}
