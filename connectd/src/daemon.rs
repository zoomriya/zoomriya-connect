//! connectd running: the link on the box's port, with no ZOOMRIYA server. At
//! home, devices pair and connect over the home network; away, after
//! an introduction on public servers, or through the box's own relay behind its
//! onion service while punching finds a direct path.

use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use tracing::{info, warn};
use zoomriya_keys::{SecretKey, guest::GuestKey, secret::MeetSecret};

use crate::{
    away::Away,
    config::Config,
    devices::Devices,
    guests::Guests,
    link::{Link, LinkConfig, Live},
    names::Names,
    reach::Reach,
    relay::Relay,
};
use zoomriya_punch::Seen;
use zoomriya_tor::Tor;

/// Everything connectd shares between its parts.
pub struct Ctx {
    /// Settings.
    pub cfg: Config,
    /// The box key.
    pub box_key: SecretKey,
    /// Paired devices.
    pub devices: Arc<Devices>,
    /// Live connections, while the link runs.
    pub live: Mutex<Option<Live>>,
    /// The box's own secret for introductions: every device's is made from it
    /// ([`MeetSecret::for_device`]).
    pub meet_secret: MeetSecret,
    /// The one secret earlier versions gave every device, while any device
    /// still has no other.
    pub shared_secret: Mutex<Option<MeetSecret>>,
    /// The box's guest key, in every guest link.
    guest_key: Mutex<GuestKey>,
    /// What the box knows about being reached from away.
    pub reach: Mutex<Reach>,
    /// The box's public IPv4 address, as STUN servers saw it.
    pub seen: tokio::sync::watch::Sender<Option<Seen>>,
    /// Tor, while remote access is on.
    tor: Mutex<Option<Tor>>,
    /// The box's onion address, once known. It never changes.
    pub onion: Arc<Mutex<Option<String>>>,
    /// Whether devices may reach the box away from home.
    pub away: Away,
    /// The family's own name.
    pub names: Arc<Names>,
    /// The guests' door and onion service.
    pub guests: Guests,
    /// The public servers through which devices and guests find the box.
    pub meet: crate::meet::Hub,
}

impl std::fmt::Debug for Ctx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ctx")
    }
}

impl Ctx {
    /// Reads the box key and devices from the data directory.
    pub fn open(cfg: Config) -> Result<Self> {
        std::fs::create_dir_all(&cfg.data_dir)
            .with_context(|| format!("making {}", cfg.data_dir.display()))?;
        Ok(Self {
            box_key: crate::files::key(&cfg.box_key())?,
            devices: Arc::new(Devices::open(&crate::link::devices_file(&cfg.data_dir))?),
            live: Mutex::new(None),
            meet_secret: crate::files::meet_secret(&cfg.meet_secret())?,
            shared_secret: Mutex::new(crate::files::existing_secret(&cfg.shared_secret())?),
            guest_key: Mutex::new(crate::files::guest_key(&cfg.guest_key())?),
            reach: Mutex::default(),
            seen: tokio::sync::watch::Sender::new(None),
            tor: Mutex::default(),
            onion: Arc::default(),
            away: Away::open(&cfg.away_file())?,
            names: Arc::new(Names::open(&cfg.names_file())?),
            guests: Guests::default(),
            meet: crate::meet::Hub::default(),
            cfg,
        })
    }

    /// Tor, if it runs now.
    pub fn tor(&self) -> Option<Tor> {
        self.tor.lock().ok().and_then(|t| t.clone())
    }

    fn set_tor(&self, tor: Option<Tor>) {
        if let Ok(mut t) = self.tor.lock() {
            *t = tor;
        }
    }

    /// The box's guest key.
    pub fn guest_key(&self) -> GuestKey {
        self.guest_key
            .lock()
            .map(|k| k.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Makes a new guest key: whoever had an earlier guest link learns
    /// nothing more about the box. Only when no link is left: those out there
    /// hold the old one.
    pub fn renew_guest_key(&self) -> Result<()> {
        let new = crate::files::new_guest_key(&self.cfg.guest_key())?;
        *self.guest_key.lock().map_err(|e| anyhow::anyhow!("{e}"))? = new;
        self.guests.look_again();
        Ok(())
    }
}

/// Runs the link until `stop` finishes, then closes it.
pub async fn run(ctx: Arc<Ctx>, stop: impl Future<Output = ()>) -> Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    let relay = if ctx.cfg.tor {
        let relay =
            Relay::start(ctx.box_key.public(), ctx.devices.clone(), ctx.away.clone()).await?;
        tasks.spawn(keep_tor(ctx.clone(), relay.addr));
        Some(relay)
    } else {
        None
    };
    let link = Link::start(
        ctx.box_key.clone(),
        LinkConfig {
            bind: vec![
                SocketAddr::from((Ipv4Addr::UNSPECIFIED, ctx.cfg.port)),
                SocketAddr::from((Ipv6Addr::UNSPECIFIED, ctx.cfg.port)),
            ],
            targets: ctx.cfg.targets.clone(),
            pairing_from_loopback: false,
            meet_secret: Some(ctx.meet_secret.clone()),
            relay: relay.as_ref().map(|r| r.url.clone()),
            onion: ctx.onion.clone(),
            away: ctx.away.clone(),
        },
        ctx.devices.clone(),
    )
    .await?;
    if let Ok(mut l) = ctx.live.lock() {
        *l = Some(link.live.clone());
    }
    info!("link on");
    tasks.spawn(crate::reach::keep(
        ctx.clone(),
        link.router.endpoint().clone(),
    ));
    // Devices learn the address through the relay or the public servers, and
    // both sides punch.
    let mut punching = tokio::spawn(zoomriya_punch::keep(
        link.router.endpoint().clone(),
        ctx.away.subscribe(),
        |on| *on,
        ctx.seen.clone(),
    ));
    tasks.spawn(crate::meet::keep(ctx.clone()));
    tasks.spawn(crate::meet::devices(
        ctx.clone(),
        link.router.endpoint().clone(),
    ));
    tasks.spawn(crate::names::keep(ctx.clone()));
    tasks.spawn(crate::guests::keep(ctx.clone()));
    tasks.spawn(crate::web_guests::keep(ctx.clone()));
    let mdns = announce(&ctx)
        .map_err(|e| warn!("announcing on the home network: {e:#}"))
        .ok();
    let lost = async { matches!((&mut punching).await, Ok(Err(zoomriya_punch::SocketLost))) };
    let lost = tokio::select! {
        () = stop => false,
        true = lost => true,
    };
    punching.abort();
    tasks.shutdown().await;
    ctx.set_tor(None);
    if let Some(m) = mdns {
        let _ = m.shutdown();
    }
    info!("stopping");
    if let Ok(mut l) = ctx.live.lock() {
        *l = None;
    }
    link.router.shutdown().await.ok();
    if let Some(r) = relay {
        r.stop().await;
    }
    // systemd starts connectd again, with a new socket.
    anyhow::ensure!(!lost, "iroh lost its UDP socket");
    Ok(())
}

/// How soon Tor is started again when it could not start: turned off and on at
/// once, the one before may still be letting go of its files.
const TOR_AGAIN: Duration = Duration::from_secs(5);

/// Runs Tor, with the onion service in front of the relay at `relay`, while
/// remote access is on, and stops it while it is off.
async fn keep_tor(ctx: Arc<Ctx>, relay: SocketAddr) {
    let mut away = ctx.away.subscribe();
    loop {
        if away.wait_for(|on| *on).await.is_err() {
            return;
        }
        let started = start_tor(&ctx).and_then(|t| Ok((t.serve("box-relay", relay)?, t)));
        let (onion, tor) = match started {
            Ok(s) => s,
            Err(e) => {
                warn!("Tor: {e:#}");
                tokio::time::sleep(TOR_AGAIN).await;
                continue;
            }
        };
        if let Ok(mut o) = ctx.onion.lock() {
            *o = Some(onion.address.clone());
        }
        ctx.set_tor(Some(tor));
        ctx.guests.look_again();
        let off = away.wait_for(|on| !*on).await.map(|_| ());
        ctx.set_tor(None);
        drop(onion);
        if off.is_err() {
            return;
        }
        info!("Tor stopped: remote access is off");
    }
}

/// Tor. It joins the network in the background.
fn start_tor(ctx: &Ctx) -> Result<Tor> {
    for dir in [ctx.cfg.tor_state(), ctx.cfg.tor_cache()] {
        std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
        restrict(&dir)?;
    }
    Tor::start(&ctx.cfg.tor_state(), &ctx.cfg.tor_cache(), None)
}

/// Tor refuses folders others can read or write.
fn restrict(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restricting {}", dir.display()))
}

/// Announces the link on the home network, with the box key, so the laptop
/// app finds the box to pair (zoomriya_proto::link::MDNS_SERVICE). Its own
/// host name, so it never clashes with the box's `zoomriya-xxxx.local`.
fn announce(ctx: &Ctx) -> Result<mdns_sd::ServiceDaemon> {
    use zoomriya_proto::link::{MDNS_KEY, MDNS_SERVICE};
    let key = ctx.box_key.public().to_z32();
    let short = &key[..8];
    let mdns = mdns_sd::ServiceDaemon::new()?;
    let info = mdns_sd::ServiceInfo::new(
        MDNS_SERVICE,
        &format!("ZOOMRIYA Box {short}"),
        &format!("zoomriya-link-{short}.local."),
        "",
        ctx.cfg.port,
        &[(MDNS_KEY, key.as_str())][..],
    )?
    .enable_addr_auto();
    mdns.register(info)?;
    info!("announced on the home network");
    Ok(mdns)
}
