//! The connection to a paired box: iroh, pinned to the box key, over the
//! home network, the box's direct addresses, or the box's own relay through
//! Tor. One connection, reopened when it drops; one stream per web request
//! ([`Client::web`]).
//!
//! Three tries race; the first to connect wins:
//!
//! | Try | Addresses |
//! |---|---|
//! | Remembered | From pairing, the box's welcome, earlier lookups; and the box's relay through Tor, if it has one |
//! | Looked up | The home network (mDNS) |
//! | Introduced | Both sides tell each other their addresses in sealed messages on public servers ([`zoomriya_keys::meet`]), and punch. No Tor needed |
//!
//! Through the relay, iroh punches a direct path and moves to it without
//! dropping the connection. A direct path that was lost is looked for again at
//! once ([`BACK`]). For punching, the public IPv4 address of this network
//! is found while no direct path is up ([`zoomriya_punch`]).

use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use iroh::{
    Endpoint, EndpointAddr, TransportAddr,
    endpoint::{Connection, RecvStream, SendStream},
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{debug, info, warn};

use crate::{Relay, connect_through, find};
use zoomriya_keys::{
    PublicKey,
    meet::{Answer, Offer, new_topic},
    secret::{MAX_ADDRS as MOST_TOLD, MeetSecret, day},
};
use zoomriya_proto::addrs::is_public;
use zoomriya_proto::link::{FromBox, LINK_ALPN, MAX_LINE, STREAM_CONTROL, STREAM_WEB, ToBox};
use zoomriya_punch::{Seen, counter::Counter, opening};

/// The link's protocol version.
const VERSION: u32 = 1;
/// Most addresses kept for the box.
const MAX_ADDRS: usize = 16;
/// How long one try to reach the box may take.
const CONNECT: Duration = Duration::from_secs(10);
/// How long the remembered addresses get before looking for new ones.
const KNOWN: Duration = Duration::from_secs(5);
/// How long to listen on the home network.
const LOOK: Duration = Duration::from_secs(3);
/// How long a try through Tor may take: joining the Tor network, then
/// reaching the onion service.
const THROUGH_TOR: Duration = Duration::from_secs(90);

/// Before anybody else is asked: at home the box answers well within this.
const AT_HOME: Duration = Duration::from_millis(1500);
/// How long the first offer waits for this network's public IPv4 address.
const OWN_ADDRESS: Duration = Duration::from_secs(6);
/// How often the offer is repeated until the connection is up.
const OFFER_AGAIN: Duration = Duration::from_secs(4);
/// How long the box gets to hear which ports this device's router uses.
const TOLD: Duration = Duration::from_millis(1200);
/// How long to go on offering.
const INTRODUCED: Duration = Duration::from_secs(60);

/// What the app keeps about the box between starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// Where the box can be reached.
    pub addrs: Vec<SocketAddr>,
    /// This device's secret for introductions.
    pub meet_secret: Option<MeetSecret>,
    /// The box's onion address. A new one is used from the next start.
    pub onion: Option<String>,
}

/// Called whenever [`Known`] changes, so the app can save it. Returns whether
/// it did.
pub type OnChange = Arc<dyn Fn(&Known) -> bool + Send + Sync>;

/// How the connection to the box runs now, for the apps to adapt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Not connected.
    Down,
    /// Straight to the box: full speed.
    Direct,
    /// Through the box's relay over Tor: send less.
    Relay,
}

impl Path {
    /// Its name, as the browser sees it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Direct => "direct",
            Self::Relay => "relay",
        }
    }
}

/// How long a page waits for the connection before it says the box cannot be
/// reached. The search goes on.
const PAGE_WAITS: Duration = Duration::from_secs(12);

/// Why the box is not reached, as far as this device can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// Nothing outside answers: no internet, or the network lets nothing of
    /// ours through.
    Network,
    /// The internet works, but the box does not answer: it is off, has no
    /// internet, or remote access is off.
    Box,
    /// The box answered, but the two networks let no direct connection
    /// through.
    Path,
}

/// A direct path was lost (this device or the box stood still, or the network
/// changed): the waits before each try to get one again. iroh by itself looks
/// once a minute, and until then everything goes through Tor.
const BACK: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
];
/// How long a direct path gets to come up once the box was asked.
const COMES_BACK: Duration = Duration::from_secs(5);

/// After a failed try, the wait before the next, doubling up to the last.
const RETRY: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

type Dialling<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Connection>> + Send + 'a>>;

/// A paired box, and the connection to it.
pub struct Client {
    ep: Endpoint,
    box_key: PublicKey,
    known: Arc<Mutex<Known>>,
    /// The connection, while one is up.
    conn: tokio::sync::watch::Sender<Option<Connection>>,
    /// Held by whoever is connecting, and by nobody else: asking whether a
    /// connection is up never waits.
    dialling: tokio::sync::Mutex<()>,
    /// Somebody waits for the connection: no pause before the next try.
    wanted: tokio::sync::Notify,
    on_change: OnChange,
    relay: Option<Relay>,
    path: tokio::sync::watch::Sender<Path>,
    keeper: Mutex<Option<tokio::task::JoinHandle<()>>>,
    punching: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// This network's public IPv4 address.
    seen: tokio::sync::watch::Sender<Option<Seen>>,
    /// Which ports a strict router uses.
    counter: Counter,
    servers: Vec<String>,
    trouble: tokio::sync::watch::Sender<Option<Trouble>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("box_key", &self.box_key.fmt_short().to_string())
            .finish()
    }
}

fn merge(into: &mut Vec<SocketAddr>, new: &[SocketAddr]) -> bool {
    let before = into.clone();
    for a in new {
        if !into.contains(a) {
            into.insert(0, *a);
        }
    }
    into.truncate(MAX_ADDRS);
    *into != before
}

fn is_up(c: &Option<Connection>) -> bool {
    c.as_ref().is_some_and(|c| c.close_reason().is_none())
}

/// Changes what is known, and has the app save it. What it could not save is
/// not kept either (`false`), so the next time is a change again.
fn learn(known: &Mutex<Known>, on_change: &OnChange, f: impl FnOnce(&mut Known)) -> bool {
    let Ok(mut k) = known.lock() else {
        return false;
    };
    let before = k.clone();
    f(&mut k);
    if *k == before {
        return true;
    }
    let now = k.clone();
    drop(k);
    let saved = on_change(&now);
    if !saved && let Ok(mut k) = known.lock() {
        *k = before;
    }
    saved
}

/// Gets a lost direct path back. iroh looks for one the moment another
/// connection to the same box opens, and uses what it finds for every
/// connection: this opens one, which carries nothing, and closes it again.
async fn back_to_direct(
    ep: Endpoint,
    to: EndpointAddr,
    mut path: tokio::sync::watch::Receiver<Path>,
) {
    for wait in BACK {
        tokio::time::sleep(wait).await;
        if *path.borrow() != Path::Relay {
            return;
        }
        match tokio::time::timeout(CONNECT, ep.connect(to.clone(), LINK_ALPN)).await {
            Ok(Ok(asking)) => {
                let _ = tokio::time::timeout(COMES_BACK, async {
                    drop(path.wait_for(|p| *p != Path::Relay).await);
                })
                .await;
                asking.close(0u32.into(), b"bye");
            }
            Ok(Err(e)) => debug!("no direct path yet: {e:#}"),
            Err(_) => debug!("no direct path yet: the box did not answer"),
        }
    }
}

impl Client {
    /// A client for the box at `box_key`, with what pairing and earlier
    /// connections told about it. `ep` uses the device's link key.
    /// `relay`: the box's relay through Tor, if `ep` reaches it
    /// ([`crate::endpoint_via`]).
    pub fn new(
        ep: Endpoint,
        box_key: PublicKey,
        known: Known,
        relay: Option<Relay>,
        on_change: OnChange,
    ) -> Self {
        Self {
            ep,
            box_key,
            known: Arc::new(Mutex::new(known)),
            conn: tokio::sync::watch::Sender::new(None),
            dialling: tokio::sync::Mutex::new(()),
            wanted: tokio::sync::Notify::new(),
            on_change,
            relay,
            path: tokio::sync::watch::Sender::new(Path::Down),
            keeper: Mutex::new(None),
            punching: Mutex::new(None),
            seen: tokio::sync::watch::Sender::new(None),
            counter: Counter::default(),
            servers: zoomriya_meet::SERVERS.map(String::from).to_vec(),
            trouble: tokio::sync::watch::Sender::new(None),
        }
    }

    /// Other public servers than [`zoomriya_meet::SERVERS`]; none turns the
    /// third try off.
    #[must_use]
    pub fn with_servers(mut self, servers: Vec<String>) -> Self {
        self.servers = servers;
        self
    }

    /// Why the box is not reached; `None` while connected or not known yet.
    pub fn trouble(&self) -> Option<Trouble> {
        *self.trouble.borrow()
    }

    /// How the connection runs now.
    pub fn path(&self) -> Path {
        *self.path.borrow()
    }

    /// Keeps a connection up from now on, reconnecting when it drops: the
    /// way through Tor is ready before the first request, not built on it.
    /// [`Self::close`] stops it.
    pub fn keep_connected(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let mut failed = 0;
            loop {
                let Some(c) = me.upgrade() else { return };
                match c.connection().await {
                    Ok(conn) => {
                        failed = 0;
                        drop(c);
                        conn.closed().await;
                        info!("connection to the box dropped");
                    }
                    Err(e) => {
                        info!("box not reached: {e:#}");
                        tokio::select! {
                            () = tokio::time::sleep(RETRY[failed]) => {}
                            () = c.wanted.notified() => {}
                        }
                        drop(c);
                        failed = (failed + 1).min(RETRY.len() - 1);
                    }
                }
            }
        });
        if let Ok(mut k) = self.keeper.lock()
            && let Some(old) = k.replace(task)
        {
            old.abort();
        }
        // Both sides learn each other's addresses through the relay or the
        // public servers; without either there is nobody to tell.
        if self.relay.is_none() && (self.meet_secret().is_none() || self.servers.is_empty()) {
            return;
        }
        self.find_address();
    }

    /// Finds this network's public IPv4 address while no direct path is up.
    fn find_address(&self) {
        let finding = zoomriya_punch::keep(
            self.ep.clone(),
            self.path.subscribe(),
            |path| *path != Path::Direct,
            self.seen.clone(),
        );
        let task = tokio::spawn(async move {
            if finding.await.is_err() {
                warn!("no direct path until the network changes: iroh lost its UDP socket");
            }
        });
        if let Ok(mut p) = self.punching.lock()
            && let Some(old) = p.replace(task)
        {
            old.abort();
        }
    }

    /// Reaches the box only by an introduction on the public servers: no Tor,
    /// no home network, no remembered address. Where it was
    /// reached, and how the internet sees this network.
    pub async fn check_introduced(&self) -> (Result<String>, Option<Seen>) {
        self.find_address();
        let reached = self.introduced().await.map(|conn| {
            let at = conn
                .paths()
                .iter()
                .find(|p| p.is_selected())
                .map(|p| format!("{:?}", p.remote_addr()));
            conn.close(0u32.into(), b"bye");
            at.unwrap_or_default()
        });
        (reached, *self.seen.borrow())
    }

    /// Follows `conn`'s paths into [`Self::path`] until it closes.
    fn watch_path(&self, conn: Connection) {
        let path = self.path.clone();
        let ep = self.ep.clone();
        let (box_key, known) = (self.box_key, self.known.clone());
        tokio::spawn(async move {
            use futures::StreamExt;
            // Dropped with the connection: the tries end too.
            let mut back = tokio::task::JoinSet::new();
            let mut paths = conn.paths_stream();
            while let Some(list) = paths.next().await {
                let direct = list.iter().any(|p| p.is_selected() && p.is_ip());
                let now = if direct { Path::Direct } else { Path::Relay };
                let before = path.send_replace(now);
                if before != now {
                    info!(path = now.as_str(), "the connection's path");
                }
                if (before, now) == (Path::Direct, Path::Relay) {
                    back.abort_all();
                    let addrs = known.lock().map(|k| k.addrs.clone()).unwrap_or_default();
                    let to =
                        EndpointAddr::from_parts(box_key, addrs.into_iter().map(TransportAddr::Ip));
                    back.spawn(back_to_direct(ep.clone(), to, path.subscribe()));
                }
            }
            path.send_replace(Path::Down);
        });
    }

    /// Closes the connection and the endpoint, telling the box.
    pub async fn close(&self) {
        if let Some(k) = self.keeper.lock().ok().and_then(|mut k| k.take()) {
            k.abort();
        }
        if let Some(p) = self.punching.lock().ok().and_then(|mut p| p.take()) {
            p.abort();
        }
        if let Some(c) = self.conn.send_replace(None) {
            c.close(0u32.into(), b"bye");
        }
        self.ep.close().await;
    }

    /// The box's addresses as known now.
    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.known
            .lock()
            .map(|k| k.addrs.clone())
            .unwrap_or_default()
    }

    /// This device's secret for introductions, as known now.
    pub fn meet_secret(&self) -> Option<MeetSecret> {
        self.known.lock().ok().and_then(|k| k.meet_secret.clone())
    }

    /// Whether a connection is up now.
    pub fn connected(&self) -> bool {
        is_up(&self.conn.borrow())
    }

    fn note_addrs(&self, new: &[SocketAddr]) {
        learn(&self.known, &self.on_change, |k| {
            merge(&mut k.addrs, new);
        });
    }

    async fn dial(&self) -> Result<Connection> {
        let to = |addrs: Vec<SocketAddr>| {
            EndpointAddr::from_parts(self.box_key, addrs.into_iter().map(TransportAddr::Ip))
        };
        let known = self.addrs();
        let remembered = async {
            anyhow::ensure!(
                !known.is_empty() || self.relay.is_some(),
                "no address remembered"
            );
            let to = to(known.clone());
            match &self.relay {
                Some(r) => {
                    tokio::time::timeout(THROUGH_TOR, connect_through(&self.ep, to, r)).await
                }
                None => tokio::time::timeout(KNOWN, self.ep.connect(to, LINK_ALPN))
                    .await
                    .map(|r| r.map_err(Into::into)),
            }
            .context("the box could not be reached")?
        };
        let looked_up = async {
            let mut found = find::the_box(&self.box_key, LOOK).await.unwrap_or_default();
            found.retain(|a| !known.contains(a));
            anyhow::ensure!(!found.is_empty(), "the box could not be found");
            debug!(?found, "the box is somewhere new");
            let conn = tokio::time::timeout(CONNECT, self.ep.connect(to(found.clone()), LINK_ALPN))
                .await
                .context("the box could not be reached")??;
            // Anyone at home can announce addresses: kept only now that the
            // box itself answered there.
            self.note_addrs(&found);
            Ok(conn)
        };
        let (conn, _) = futures::future::select_ok([
            Box::pin(remembered) as Dialling<'_>,
            Box::pin(looked_up),
            Box::pin(self.introduced()),
        ])
        .await?;
        Ok(conn)
    }

    /// Tells the box where this device is through the public servers, and
    /// connects once it answers: by then it is punching from its side.
    async fn introduced(&self) -> Result<Connection> {
        let secret = &self
            .meet_secret()
            .context("paired without the secret for introductions")?;
        anyhow::ensure!(!self.servers.is_empty(), "no public servers");
        tokio::time::sleep(AT_HOME).await;

        let answer_at = new_topic()?;
        let (out, _) = tokio::sync::broadcast::channel(8);
        let (got_tx, mut got) = tokio::sync::mpsc::channel(16);
        let topics = tokio::sync::watch::Sender::new(vec![answer_at.clone()]);
        let up = tokio::sync::watch::Sender::new(0usize);
        let tls = zoomriya_meet::tls()?;
        // Dropping these leaves the servers.
        let mut on = tokio::task::JoinSet::new();
        for server in &self.servers {
            on.spawn(zoomriya_meet::keep(
                server.clone(),
                tls.clone(),
                topics.subscribe(),
                got_tx.clone(),
                out.clone(),
                up.clone(),
            ));
        }

        let mut seen = self.seen.subscribe();
        let known = seen.wait_for(Option::is_some);
        let _ = tokio::time::timeout(OWN_ADDRESS, async { drop(known.await) }).await;
        let mut up = up.subscribe();
        let mut again = tokio::time::interval(OFFER_AGAIN);
        let end = tokio::time::sleep(INTRODUCED);
        tokio::pin!(end);
        let mut trying: Option<Dialling<'_>> = None;
        let mut heard = false;
        let guessed = tokio::sync::watch::Sender::new(Vec::new());
        let mut guess = guessed.subscribe();
        loop {
            tokio::select! {
                () = &mut end => {
                    let on = *up.borrow();
                    let (trouble, why) = match (on, heard) {
                        (_, true) => (Trouble::Path, "the box answered, but no direct path was found"),
                        (0, _) => (Trouble::Network, "no public server could be reached"),
                        (_, false) => (Trouble::Box, "the box did not answer on the public servers"),
                    };
                    self.trouble.send_replace(Some(trouble));
                    info!("not introduced: {why}");
                    anyhow::bail!(why);
                }
                _ = again.tick() => self.offer(secret, &answer_at, &guessed, &out)?,
                // A server that came up later, or a new address, has not
                // heard the offer.
                r = up.changed() => { r?; self.offer(secret, &answer_at, &guessed, &out)?; }
                r = seen.changed() => { r?; self.offer(secret, &answer_at, &guessed, &out)?; }
                r = guess.changed() => { r?; self.offer(secret, &answer_at, &guessed, &out)?; }
                Some(m) = got.recv(), if trying.is_none() => {
                    let Ok(answer) = Answer::open(&m, secret, &answer_at) else { continue };
                    debug!(addrs = ?answer.addrs, guessed = ?answer.guessed, "the box answered on a public server");
                    if answer.addrs.is_empty() && answer.guessed.is_empty() {
                        continue;
                    }
                    heard = true;
                    self.note_addrs(&answer.addrs);
                    trying = Some(Box::pin(self.dial_answer(answer, guessed.clone())));
                }
                r = async {
                    match trying.as_mut() {
                        Some(t) => t.await,
                        None => std::future::pending().await,
                    }
                } => match r {
                    Ok(c) => {
                        info!("introduced to the box through a public server");
                        return Ok(c);
                    }
                    Err(e) => {
                        debug!("introduced, but {e:#}");
                        trying = None;
                    }
                },
            }
        }
    }

    /// Connects to where the box says it is. Behind a strict router, says in
    /// `guessed` where the box may see this device.
    async fn dial_answer(
        &self,
        answer: Answer,
        guessed: tokio::sync::watch::Sender<Vec<SocketAddr>>,
    ) -> Result<Connection> {
        // The box's own punched address: another's port is a guess, while
        // nothing says its router opened it.
        let v4 = answer.addrs.iter().rev().find_map(|a| match a {
            SocketAddr::V4(a) => Some(*a),
            SocketAddr::V6(_) => None,
        });
        let all = answer.addrs.into_iter().chain(answer.guessed);
        let to = EndpointAddr::from_parts(self.box_key, all.map(TransportAddr::Ip));
        let ep = self.ep.clone();
        let mut dialling = tokio::task::JoinSet::new();
        let start = || {
            dialling.spawn(async move { ep.connect(to, LINK_ALPN).await });
        };
        let strict = matches!(*self.seen.borrow(), Some(Seen::Strict(_)));
        match v4 {
            Some(v4) if strict => {
                let tell = |ports: Vec<SocketAddrV4>| {
                    guessed.send_replace(ports.into_iter().map(SocketAddr::V4).collect());
                };
                // Only opens this router, until the box has heard which port
                // that took and opened its own ([`opening`]).
                let open = || {
                    opening::open(&self.ep, &[v4]);
                };
                let ports = self.counter.around(v4, open).await;
                if ports.is_empty() {
                    tell(self.counter.around(v4, start).await);
                } else {
                    tell(ports);
                    opening::keep_open(self.ep.clone(), vec![v4], TOLD).await;
                    start();
                }
            }
            _ => start(),
        }
        let r = tokio::time::timeout(CONNECT, dialling.join_next()).await;
        Ok(r.context("no direct path")?.context("not dialled")???)
    }

    /// Leaves an offer with every address the box could send to.
    fn offer(
        &self,
        secret: &MeetSecret,
        answer_at: &str,
        guessed: &tokio::sync::watch::Sender<Vec<SocketAddr>>,
        out: &tokio::sync::broadcast::Sender<String>,
    ) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let addrs = self
            .ep
            .addr()
            .addrs
            .into_iter()
            .filter_map(|a| match a {
                TransportAddr::Ip(a) if is_public(a.ip()) => Some(a),
                _ => None,
            })
            .take(MOST_TOLD)
            .collect();
        let sealed = Offer {
            time: now,
            device: self.ep.id(),
            addrs,
            guessed: guessed.borrow().clone(),
            answer: answer_at.to_owned(),
        }
        .seal(secret, self.ep.secret_key(), &self.box_key)?;
        // Nobody connected yet: said again when a server is.
        let _ = out.send(zoomriya_meet::event(
            &secret.meet_topic(day(now)),
            &sealed,
            now,
        )?);
        Ok(())
    }

    fn up_now(&self) -> Option<Connection> {
        self.conn
            .borrow()
            .clone()
            .filter(|c| c.close_reason().is_none())
    }

    /// The connection for a page: waits a little for the one being made
    /// ([`Self::keep_connected`]), not for the whole search.
    async fn soon(&self) -> Result<Connection> {
        let kept = self
            .keeper
            .lock()
            .is_ok_and(|k| k.as_ref().is_some_and(|k| !k.is_finished()));
        if !kept {
            return self.connection().await;
        }
        if let Some(c) = self.up_now() {
            return Ok(c);
        }
        self.wanted.notify_one();
        let mut conn = self.conn.subscribe();
        let up = tokio::time::timeout(PAGE_WAITS, conn.wait_for(is_up))
            .await
            .context("the box is not reached yet")??
            .clone();
        up.context("the box is not reached yet")
    }

    /// The connection, reopened if it dropped.
    pub async fn connection(&self) -> Result<Connection> {
        if let Some(c) = self.up_now() {
            return Ok(c);
        }
        let _one = self.dialling.lock().await;
        // Whoever held it may have connected.
        if let Some(c) = self.up_now() {
            return Ok(c);
        }
        let conn = self.dial().await?;
        self.trouble.send_replace(None);
        info!(box_key = %self.box_key.fmt_short(), "connected to the box");
        self.control(&conn).await?;
        self.watch_path(conn.clone());
        self.conn.send_replace(Some(conn.clone()));
        Ok(conn)
    }

    /// Says hello, and keeps listening for what the box says about itself.
    async fn control(&self, conn: &Connection) -> Result<()> {
        let (mut send, recv) = conn.open_bi().await?;
        let mut hello = vec![STREAM_CONTROL];
        hello.extend(serde_json::to_vec(&ToBox::Hello { version: VERSION })?);
        hello.push(b'\n');
        send.write_all(&hello).await?;
        let known = self.known.clone();
        let on_change = self.on_change.clone();
        // `send` stays: closing it would end the control stream.
        tokio::spawn(async move {
            let mut recv = BufReader::new(recv);
            let mut line = String::new();
            loop {
                line.clear();
                match recv.read_line(&mut line).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) if line.len() > MAX_LINE => return,
                    Ok(_) => {}
                }
                let (addrs, secret, onion) = match serde_json::from_str::<FromBox>(&line) {
                    Ok(FromBox::Welcome {
                        addrs,
                        meet_secret,
                        onion,
                    }) => (addrs, meet_secret, onion),
                    Ok(FromBox::Addrs { addrs }) => (addrs, None, None),
                    Ok(FromBox::Refused { message, .. }) => {
                        info!("the box says: {message}");
                        continue;
                    }
                    _ => continue,
                };
                let secret = secret.and_then(|s| MeetSecret::from_b64(&s).ok());
                let given = secret.is_some();
                let saved = learn(&known, &on_change, |k| {
                    merge(&mut k.addrs, &addrs);
                    if secret.is_some() {
                        k.meet_secret = secret;
                    }
                    if onion.is_some() {
                        k.onion = onion;
                    }
                });
                // Said only once it is safe: from then on the box listens
                // for this device with its own secret alone.
                if given
                    && saved
                    && let Ok(mut kept) = serde_json::to_vec(&ToBox::Kept)
                {
                    kept.push(b'\n');
                    if send.write_all(&kept).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok(())
    }

    /// Asks the box to forget this device, and waits until it has: the box
    /// closes the connection once the device is off its list.
    pub async fn unpair(&self) -> Result<()> {
        let conn = self.connection().await?;
        let (mut send, _recv) = conn.open_bi().await?;
        let mut msg = vec![STREAM_CONTROL];
        msg.extend(serde_json::to_vec(&ToBox::Unpair)?);
        msg.push(b'\n');
        send.write_all(&msg).await?;
        send.finish()?;
        tokio::time::timeout(CONNECT, conn.closed())
            .await
            .context("the box did not confirm")?;
        self.conn.send_replace(None);
        Ok(())
    }

    /// A stream to one of the box's web servers by its name, such as `apps`
    /// or `desktop`.
    pub async fn web(&self, target: &str) -> Result<(SendStream, RecvStream)> {
        anyhow::ensure!(target.len() < 256, "target name too long");
        let conn = self.soon().await?;
        let (mut send, recv) = match conn.open_bi().await {
            Ok(s) => s,
            Err(_) => {
                // Dropped just now: once more, on a fresh connection.
                self.conn.send_if_modified(|c| {
                    let same = c
                        .as_ref()
                        .is_some_and(|c| c.stable_id() == conn.stable_id());
                    if same {
                        *c = None;
                    }
                    same
                });
                self.soon().await?.open_bi().await?
            }
        };
        let mut head = vec![STREAM_WEB, target.len() as u8];
        head.extend_from_slice(target.as_bytes());
        send.write_all(&head).await?;
        Ok((send, recv))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_addresses_first_and_capped() {
        let a = |p: u16| SocketAddr::from(([192, 168, 1, 20], p));
        let mut known = vec![a(1)];
        assert!(merge(&mut known, &[a(2), a(1)]));
        assert_eq!(known, vec![a(2), a(1)]);
        assert!(!merge(&mut known, &[a(1)]));
        let many: Vec<_> = (10..40).map(a).collect();
        merge(&mut known, &many);
        assert_eq!(known.len(), MAX_ADDRS);
    }

    /// With no box to be found, a page is told so in seconds while the search
    /// goes on, and asking for the state never waits.
    #[tokio::test(start_paused = true)]
    async fn a_page_does_not_wait_for_the_whole_search() {
        crate::use_crypto();
        let key = |n| zoomriya_keys::SecretKey::from_bytes(&[n; 32]);
        let ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(key(1))
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .expect("endpoint");
        let c = Arc::new(
            Client::new(
                ep,
                key(2).public(),
                Known::default(),
                None,
                Arc::new(|_| true),
            )
            .with_servers(Vec::new()),
        );
        c.keep_connected();
        // Somebody is connecting, for as long as it takes.
        let _dialling = c.dialling.lock().await;
        let began = tokio::time::Instant::now();
        assert!(c.web("apps").await.is_err());
        assert!(began.elapsed() < PAGE_WAITS + Duration::from_secs(2));
        assert!(!c.connected());
    }

    #[test]
    fn saved_only_when_something_changed() {
        let saves = Arc::new(Mutex::new(0));
        let s = saves.clone();
        let on_change: OnChange = Arc::new(move |_| {
            let mut n = s.lock().expect("lock");
            *n += 1;
            *n > 1
        });
        let known = Mutex::new(Known::default());
        let secret = MeetSecret::from_bytes([1; 32]);
        let set = |k: &mut Known| k.meet_secret = Some(secret.clone());
        assert!(!learn(&known, &on_change, set), "the app could not save it");
        assert!(learn(&known, &on_change, set), "and gets it again");
        assert!(learn(&known, &on_change, set));
        assert_eq!(*saves.lock().expect("lock"), 2);
    }
}
