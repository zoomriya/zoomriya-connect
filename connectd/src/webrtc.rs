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
    sync::{mpsc, oneshot},
};
use tracing::{debug, info};
use zoomriya_proto::addrs::is_public;
use zoomriya_punch::{Seen, own::Own};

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
/// Bytes waiting for data channels before answers are read no further.
const MAX_QUEUED: usize = 8 << 20;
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

/// One request from a guest.
#[derive(Debug, Deserialize)]
struct Request {
    id: u32,
    method: String,
    path: String,
    #[serde(default)]
    body: Option<String>,
}

/// The start of an answer.
#[derive(Debug, Serialize)]
struct Head {
    id: u32,
    status: u16,
    #[serde(rename = "type")]
    kind: String,
    length: Option<u64>,
}

/// Whether a guest may ask for this.
fn allowed(method: &str, path: &str) -> bool {
    let (p, query) = path.split_once('?').unwrap_or((path, ""));
    matches!(method, "GET" | "POST")
        && p.starts_with(ALLOWED)
        // The guest API's paths need no more than these, so nothing can be
        // written that a server might read as another path.
        && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b))
        && !p.contains("//")
        && query.bytes().all(|b| b.is_ascii_alphanumeric() || b"=&_-".contains(&b))
        // For connectd alone.
        && p != "/api/v1/guest/active"
}

/// What the forwarding tasks tell the loop.
struct Up {
    session: u64,
    request: u32,
    what: What,
}

enum What {
    Head(Head),
    Chunk(Bytes),
    End,
}

struct Session {
    key: u64,
    rtc: Rtc,
    agent: String,
    /// Where the guest's packets come from.
    peer: Option<SocketAddr>,
    channel: Option<ChannelId>,
    requests: HashMap<u32, tokio::task::AbortHandle>,
    queue: VecDeque<(bool, Vec<u8>)>,
    queued: usize,
    started: Instant,
    /// Since when no link of theirs opens; `None` while one does.
    unproven: Option<Instant>,
    alive: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        for r in self.requests.values() {
            r.abort();
        }
    }
}

impl Session {
    fn new(key: u64, rtc: Rtc, agent: String) -> Self {
        let now = Instant::now();
        Self {
            key,
            rtc,
            agent,
            peer: None,
            channel: None,
            requests: HashMap::new(),
            queue: VecDeque::new(),
            queued: 0,
            started: now,
            unproven: Some(now),
            alive: true,
        }
    }

    /// Photos answers a guest's request well only with a link that opens, and
    /// says "gone" (410) once it is off or has expired.
    fn judge(&mut self, status: u16) {
        match status {
            200..=299 => self.unproven = None,
            410 => {
                self.unproven.get_or_insert_with(Instant::now);
            }
            _ => {}
        }
    }

    /// Connected, but for too long without a link that opens.
    fn outstayed(&self, now: Instant) -> bool {
        self.channel.is_some()
            && self
                .unproven
                .is_some_and(|t| now.saturating_duration_since(t) > PROVE)
    }

    /// Queues a frame; [`Self::flush`] sends what fits.
    fn write(&mut self, binary: bool, bytes: Vec<u8>) {
        self.queued += bytes.len();
        self.queue.push_back((binary, bytes));
        self.flush();
    }

    fn flush(&mut self) {
        let Some(id) = self.channel else { return };
        while let Some((binary, bytes)) = self.queue.front() {
            let Some(mut ch) = self.rtc.channel(id) else {
                return;
            };
            match ch.write(*binary, bytes) {
                Ok(true) => {
                    self.queued -= bytes.len();
                    self.queue.pop_front();
                }
                Ok(false) => return,
                Err(e) => {
                    debug!("guest's data channel: {e}");
                    self.alive = false;
                    return;
                }
            }
        }
    }

    fn deliver(&mut self, up: Up) {
        let id = up.request.to_be_bytes();
        match up.what {
            What::Head(h) => {
                self.judge(h.status);
                if let Ok(json) = serde_json::to_vec(&h) {
                    self.write(false, json);
                }
            }
            What::Chunk(b) => self.write(true, [&id[..], &[0], &b].concat()),
            What::End => {
                self.requests.remove(&up.request);
                self.write(true, [&id[..], &[1]].concat());
            }
        }
    }
}

/// Makes room for one more guest. When every place is taken, whoever has been
/// connected longest without a link that opens goes; `false` if all have one.
fn make_room(sessions: &mut Vec<Session>) -> bool {
    if sessions.len() < MAX_SESSIONS {
        return true;
    }
    let oldest = sessions
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.unproven.map(|t| (t, i)))
        .min();
    let Some((_, i)) = oldest else { return false };
    debug!("a guest without a link that opens made room");
    sessions.remove(i);
    true
}

/// The box's own addresses, and its sockets.
struct Net {
    v4: UdpSocket,
    v4_port: u16,
    /// The box's address on the home network.
    home: Option<Ipv4Addr>,
    /// Bound to a lasting address, so packets leave from the one we tell.
    v6: Option<(UdpSocket, SocketAddr)>,
    looked: Instant,
}

impl Net {
    async fn new() -> Result<Self> {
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

    async fn look(&mut self) {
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

    fn v4_local(&self) -> Option<SocketAddr> {
        self.home.map(|h| SocketAddr::from((h, self.v4_port)))
    }

    async fn send(&self, to: SocketAddr, bytes: &[u8]) {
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
fn towards_the_internet() -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(a) if !a.is_unspecified() && !a.is_loopback() => Some(a),
        _ => None,
    }
}

async fn from_v6(v6: &Option<(UdpSocket, SocketAddr)>, buf: &mut [u8]) -> (usize, SocketAddr) {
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

/// Answers guests until dropped. `target`: the gateway's guests-only socket.
pub async fn run(target: PathBuf, offers: mpsc::Receiver<New>) -> Result<()> {
    let own = Own::new(zoomriya_punch::own::start_nodes().await);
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
        let queued: usize = sessions.iter().map(|s| s.queued).sum();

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
            Some(up) = up_rx.recv(), if queued < MAX_QUEUED => {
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

/// Accepts an offer. The answer tells the box's public addresses; its
/// home-network address only to a guest who is behind the same router.
fn answer(offer: &Offer, net: &Net, seen: Option<Seen>) -> Result<(Rtc, String)> {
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
fn candidate_address(line: &str) -> Option<IpAddr> {
    line.trim_start_matches("a=")
        .strip_prefix("candidate:")?
        .split_whitespace()
        .nth(4)?
        .parse()
        .ok()
}

/// Whether the guest comes from the same public IPv4 address as the box. Not
/// when the box does not know its own: then nobody learns its home address.
fn behind_our_router(sdp: &str, seen: Option<Seen>) -> bool {
    let ours = match seen {
        Some(Seen::At(a)) => *a.ip(),
        Some(Seen::Strict(ip)) => ip,
        None => return false,
    };
    offers_address(sdp, IpAddr::V4(ours))
}

fn offers_address(sdp: &str, ip: IpAddr) -> bool {
    sdp.lines().any(|l| candidate_address(l) == Some(ip))
}

/// The SDP without `hidden`: its candidate, and its mention as another's base.
fn without(sdp: &str, hidden: Option<SocketAddr>) -> String {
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

fn event(s: &mut Session, e: Event, target: &Arc<PathBuf>, up: &mpsc::Sender<Up>) {
    match e {
        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => s.alive = false,
        Event::ChannelOpen(id, label) if label == CHANNEL && s.channel.is_none() => {
            s.channel = Some(id);
            // Their time to open a link starts now.
            s.unproven = Some(Instant::now());
            if let Some(mut ch) = s.rtc.channel(id) {
                ch.set_buffered_amount_low_threshold(LOW_MARK);
            }
            info!(after = ?s.started.elapsed(), "a guest is connected directly");
        }
        Event::ChannelClose(id) if Some(id) == s.channel => s.alive = false,
        Event::ChannelBufferedAmountLow(_) => s.flush(),
        Event::ChannelData(d) if Some(d.id) == s.channel && !d.binary => {
            let Ok(r) = serde_json::from_slice::<Request>(&d.data) else {
                s.alive = false;
                return;
            };
            if s.requests.contains_key(&r.id) {
                return;
            }
            let id = r.id;
            let refused = if s.requests.len() >= MAX_REQUESTS {
                Some(429)
            } else if !allowed(&r.method, &r.path)
                || r.body.as_ref().is_some_and(|b| b.len() > MAX_BODY)
            {
                Some(404)
            } else {
                None
            };
            if let Some(status) = refused {
                refuse(s, id, status);
                return;
            }
            let from = s.peer.map(|p| p.ip());
            let task = tokio::spawn(forward(
                target.clone(),
                s.key,
                r,
                s.agent.clone(),
                from,
                up.clone(),
            ));
            s.requests.insert(id, task.abort_handle());
        }
        _ => {}
    }
}

fn head(id: u32, status: u16) -> Head {
    Head {
        id,
        status,
        kind: String::new(),
        length: Some(0),
    }
}

fn refuse(s: &mut Session, request: u32, status: u16) {
    for what in [What::Head(head(request, status)), What::End] {
        let session = s.key;
        s.deliver(Up {
            session,
            request,
            what,
        });
    }
}

async fn forward(
    target: Arc<PathBuf>,
    session: u64,
    r: Request,
    agent: String,
    from: Option<IpAddr>,
    up: mpsc::Sender<Up>,
) {
    let request = r.id;
    let mut began = false;
    if let Err(e) = send(&target, session, r, &agent, from, &up, &mut began).await {
        debug!("guest's request: {e:#}");
        if !began {
            let what = What::Head(head(request, 502));
            let _ = up
                .send(Up {
                    session,
                    request,
                    what,
                })
                .await;
        }
    }
    let _ = up
        .send(Up {
            session,
            request,
            what: What::End,
        })
        .await;
}

async fn send(
    target: &std::path::Path,
    session: u64,
    r: Request,
    agent: &str,
    from: Option<IpAddr>,
    up: &mpsc::Sender<Up>,
    began: &mut bool,
) -> Result<()> {
    let request = r.id;
    // Printable only, and not endless: it is the guest's own word.
    let agent: String = agent
        .chars()
        .filter(|c| (' '..='~').contains(c))
        .take(400)
        .collect();
    let mut req = hyper::Request::builder()
        .method(r.method.as_str())
        .uri(&r.path)
        .header(hyper::header::HOST, "guests")
        .header(hyper::header::USER_AGENT, agent);
    if let Some(ip) = from {
        req = req.header("x-zoomriya-guest", ip.to_canonical().to_string());
    }
    if r.body.is_some() {
        req = req.header(hyper::header::CONTENT_TYPE, "application/json");
    }
    let req = req.body(Full::new(Bytes::from(r.body.unwrap_or_default())))?;
    let res = request_on(target, req).await?;
    let get = |h| res.headers().get(h).and_then(|v| v.to_str().ok());
    let what = What::Head(Head {
        id: request,
        status: res.status().as_u16(),
        kind: get(hyper::header::CONTENT_TYPE)
            .unwrap_or_default()
            .to_owned(),
        length: get(hyper::header::CONTENT_LENGTH).and_then(|l| l.parse().ok()),
    });
    up.send(Up {
        session,
        request,
        what,
    })
    .await?;
    *began = true;
    let mut body = res.into_body();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        for part in data.chunks(CHUNK) {
            let what = What::Chunk(data.slice_ref(part));
            up.send(Up {
                session,
                request,
                what,
            })
            .await?;
        }
    }
    Ok(())
}

/// One HTTP request on a Unix socket.
pub async fn request_on(
    socket: &std::path::Path,
    req: hyper::Request<Full<Bytes>>,
) -> Result<hyper::Response<hyper::body::Incoming>> {
    let io = tokio::net::UnixStream::connect(socket)
        .await
        .with_context(|| format!("reaching {}", socket.display()))?;
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(io)).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(sender.send_request(req).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SONG: usize = 5 << 20;

    /// A gateway that answers every request with a song, and says who asked.
    async fn gateway(at: PathBuf, asked: mpsc::UnboundedSender<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::UnixListener::bind(at).expect("bind");
        while let Ok((mut s, _)) = l.accept().await {
            let asked = asked.clone();
            tokio::spawn(async move {
                let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).await.expect("read");
                    if n == 0 {
                        return;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let _ = asked.send(String::from_utf8_lossy(&got).to_lowercase());
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: audio/mpeg\r\ncontent-length: {SONG}\r\n\r\n"
                );
                s.write_all(head.as_bytes()).await.expect("head");
                let song: Vec<u8> = (0..SONG).map(|i| (i % 251) as u8).collect();
                let _ = s.write_all(&song).await;
            });
        }
    }

    /// A browser's side of it: connects, asks for the song and for an address
    /// that is not a guest's, and gets one whole and the other refused.
    #[tokio::test]
    async fn a_guest_gets_a_whole_song_and_nothing_else() {
        let dir = tempfile::tempdir().expect("dir");
        let target = dir.path().join("guests.sock");
        let (asked_tx, mut asked) = mpsc::unbounded_channel();
        let (offers, offers_rx) = mpsc::channel(1);
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(gateway(target.clone(), asked_tx));
        tasks.spawn(async move {
            let _ = serve(target, offers_rx, Own::new(Vec::new())).await;
        });

        let home = towards_the_internet().expect("a network");
        let socket = UdpSocket::bind((home, 0)).await.expect("socket");
        let at = socket.local_addr().expect("address");
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(at, "udp").expect("candidate"));
        let mut change = rtc.sdp_api();
        change.add_channel(CHANNEL.into());
        let (sdp, pending) = change.apply().expect("offer");
        let (reply, answer) = oneshot::channel();
        let offer = Offer {
            time: 0,
            sdp: sdp.to_sdp_string(),
            agent: "A browser".into(),
        };
        offers.send(New { offer, reply }).await.expect("offer");
        let sdp = answer.await.expect("answer").expect("accepted");
        let sdp = str0m::change::SdpAnswer::from_sdp_string(&sdp).expect("sdp");
        rtc.sdp_api().accept_answer(pending, sdp).expect("answer");

        let (mut song, mut heads, mut ended) = (Vec::new(), Vec::new(), 0);
        let mut buf = vec![0u8; 2048];
        let all = async {
            while ended < 2 {
                let wake = loop {
                    match rtc.poll_output().expect("rtc") {
                        Output::Timeout(t) => break t,
                        Output::Transmit(t) => {
                            let _ = socket.send_to(&t.contents, t.destination).await;
                        }
                        Output::Event(Event::ChannelOpen(id, _)) => {
                            let mut ch = rtc.channel(id).expect("channel");
                            for ask in [
                                r#"{"id":1,"method":"GET","path":"/api/v1/guest/visits/a/albums/1/music/b"}"#,
                                r#"{"id":2,"method":"GET","path":"/api/v1/albums"}"#,
                            ] {
                                ch.write(false, ask.as_bytes()).expect("ask");
                            }
                        }
                        Output::Event(Event::ChannelData(d)) if d.binary => match d.data[4] {
                            0 => song.extend_from_slice(&d.data[5..]),
                            _ => ended += 1,
                        },
                        Output::Event(Event::ChannelData(d)) => {
                            let h: serde_json::Value =
                                serde_json::from_slice(&d.data).expect("head");
                            heads.push((h["id"].as_u64(), h["status"].as_u64()));
                        }
                        Output::Event(_) => {}
                    }
                };
                let input = tokio::select! {
                    r = socket.recv_from(&mut buf) => {
                        let (n, source) = r.expect("packet");
                        let Ok(contents) = buf[..n].try_into() else { continue };
                        Input::Receive(Instant::now(), Receive {
                            proto: Protocol::Udp, source, destination: at, contents,
                        })
                    }
                    () = tokio::time::sleep_until(wake.into()) => Input::Timeout(Instant::now()),
                };
                rtc.handle_input(input).expect("input");
            }
        };
        tokio::time::timeout(Duration::from_secs(40), all)
            .await
            .expect("in time");

        heads.sort_unstable();
        assert_eq!(heads, [(Some(1), Some(200)), (Some(2), Some(404))]);
        assert_eq!(song.len(), SONG);
        assert!(song.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
        let first = asked.recv().await.expect("asked");
        assert!(first.starts_with("get /api/v1/guest/visits/a/albums/1/music/b "));
        assert!(first.contains(&format!("x-zoomriya-guest: {home}")));
        assert!(first.contains("user-agent: a browser"));
        assert!(asked.try_recv().is_err(), "the refused one went no further");
    }

    #[test]
    fn guests_reach_the_guest_api_only() {
        for ok in [
            ("POST", "/api/v1/guest/open"),
            (
                "GET",
                "/api/v1/guest/visits/aB-_9/albums/3/photos/7?size=web",
            ),
        ] {
            assert!(allowed(ok.0, ok.1), "{ok:?}");
        }
        for no in [
            ("GET", "/api/v1/albums"),
            ("GET", "/api/v1/guest/../albums"),
            ("GET", "/api/v1/guest/%2e%2e/albums"),
            ("GET", "/api/v1/guest//albums"),
            ("GET", "/api/v1/guest/active"),
            ("GET", "/api/v1/guest/x?a=/../"),
            ("GET", "/api/v1/guest/x HTTP/1.1\r\nHost: y"),
            ("GET", "http://other/api/v1/guest/open"),
            ("DELETE", "/api/v1/guest/open"),
            ("GET", "/api/v1/guest-links"),
        ] {
            assert!(!allowed(no.0, no.1), "{no:?}");
        }
    }

    fn session(key: u64) -> Session {
        let rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .build(Instant::now());
        Session::new(key, rtc, String::new())
    }

    #[test]
    fn places_are_for_guests_whose_link_opens() {
        let mut all: Vec<Session> = (0..MAX_SESSIONS as u64).map(session).collect();
        for s in &mut all {
            s.judge(200);
        }
        assert!(!make_room(&mut all), "nobody watching is sent away");
        // A wrong code, or an album that is not there, changes nothing.
        all[3].judge(404);
        assert!(!make_room(&mut all));
        // Links turned off: the first goes first.
        all[7].judge(410);
        all[7].unproven = Some(Instant::now() - Duration::from_secs(5));
        all[2].judge(410);
        assert!(make_room(&mut all));
        assert_eq!(all.len(), MAX_SESSIONS - 1);
        assert!(all.iter().all(|s| s.key != 7));
        assert!(make_room(&mut all), "there is a place now");
        assert_eq!(all.len(), MAX_SESSIONS - 1);
    }

    /// Everybody goes on as before but the guest who never opens a link.
    #[test]
    fn a_guest_without_a_link_does_not_stay() {
        let mut a = session(1);
        a.channel = Some(a.rtc.sdp_api().add_channel(CHANNEL.into()));
        let later = Instant::now() + PROVE + Duration::from_secs(1);
        assert!(!a.outstayed(Instant::now()));
        assert!(a.outstayed(later));
        a.judge(404);
        assert!(a.outstayed(later));
        a.judge(204);
        assert!(!a.outstayed(later));
        a.judge(410);
        assert!(!a.outstayed(Instant::now()), "time to read what it says");
        assert!(a.outstayed(later));
    }

    #[test]
    fn only_guests_behind_our_router_learn_the_home_address() {
        let sdp = "v=0\r\na=candidate:2 1 udp 1694498815 81.2.69.142 6000 typ srflx raddr 0.0.0.0 rport 9\r\n";
        let ip = |s: &str| s.parse::<Ipv4Addr>().expect("ip");
        let at = |s: &str| Some(Seen::At(s.parse().expect("addr")));
        assert!(behind_our_router(sdp, at("81.2.69.142:7000")));
        assert!(!behind_our_router(sdp, at("81.2.69.143:7000")));
        // A strict router: the port is not known, the address is.
        assert!(behind_our_router(
            sdp,
            Some(Seen::Strict(ip("81.2.69.142")))
        ));
        assert!(!behind_our_router(
            sdp,
            Some(Seen::Strict(ip("81.2.69.143")))
        ));
        assert!(!behind_our_router(sdp, None));
    }

    #[test]
    fn the_home_address_stays_hidden() {
        let sdp = "v=0\r\na=candidate:1 1 udp 2130706431 192.168.1.20 5000 typ host\r\n\
                   a=candidate:2 1 udp 1694498815 81.2.69.142 6000 typ srflx raddr 192.168.1.20 rport 5000\r\n\
                   a=end-of-candidates\r\n";
        let out = without(sdp, Some("192.168.1.20:5000".parse().expect("addr")));
        assert!(!out.contains("192.168"));
        assert!(out.contains("81.2.69.142 6000 typ srflx raddr 0.0.0.0 rport 9\r\n"));
        assert_eq!(without(sdp, None), sdp);
        assert!(offers_address(sdp, "81.2.69.142".parse().expect("ip")));
        assert!(!offers_address(sdp, "81.2.69.143".parse().expect("ip")));
    }
}
