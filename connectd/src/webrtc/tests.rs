//! Guests' tests: a browser's side of the connection, against a fake gateway.

use super::{
    sdp::{behind_our_router, offers_address, without},
    *,
};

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

/// What a browser got: songs' bytes, each answer's number and status, and how
/// many answers ended.
#[derive(Default)]
struct Got {
    song: Vec<u8>,
    heads: Vec<(Option<u64>, Option<u64>)>,
    ended: usize,
}

/// A browser's side of the connection.
struct Browser {
    rtc: Rtc,
    socket: UdpSocket,
    at: SocketAddr,
}

impl Browser {
    async fn connect(offers: &mpsc::Sender<New>) -> Self {
        let home = sockets::towards_the_internet().expect("a network");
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
        Self { rtc, socket, at }
    }

    /// Asks for `paths`, and reads until every answer ended or `most` bytes
    /// came.
    async fn get(&mut self, paths: &[&str], most: usize) -> Got {
        let mut got = Got::default();
        let mut buf = vec![0u8; 2048];
        let all = async {
            while got.ended < paths.len() && got.song.len() < most {
                let wake = loop {
                    match self.rtc.poll_output().expect("rtc") {
                        Output::Timeout(t) => break t,
                        Output::Transmit(t) => {
                            let _ = self.socket.send_to(&t.contents, t.destination).await;
                        }
                        Output::Event(Event::ChannelOpen(id, _)) => {
                            let mut ch = self.rtc.channel(id).expect("channel");
                            for (i, path) in paths.iter().enumerate() {
                                let ask = serde_json::json!({
                                    "id": i + 1, "method": "GET", "path": path
                                });
                                ch.write(false, ask.to_string().as_bytes()).expect("ask");
                            }
                        }
                        Output::Event(Event::ChannelData(d)) if d.binary => match d.data[4] {
                            0 => got.song.extend_from_slice(&d.data[5..]),
                            _ => got.ended += 1,
                        },
                        Output::Event(Event::ChannelData(d)) => {
                            let h: serde_json::Value =
                                serde_json::from_slice(&d.data).expect("head");
                            got.heads.push((h["id"].as_u64(), h["status"].as_u64()));
                        }
                        Output::Event(_) => {}
                    }
                };
                let input = tokio::select! {
                    r = self.socket.recv_from(&mut buf) => {
                        let (n, source) = r.expect("packet");
                        let Ok(contents) = buf[..n].try_into() else { continue };
                        Input::Receive(Instant::now(), Receive {
                            proto: Protocol::Udp, source, destination: self.at, contents,
                        })
                    }
                    () = tokio::time::sleep_until(wake.into()) => Input::Timeout(Instant::now()),
                };
                self.rtc.handle_input(input).expect("input");
            }
        };
        tokio::time::timeout(Duration::from_secs(40), all)
            .await
            .expect("in time");
        got
    }
}

const A_SONG: &str = "/api/v1/guest/visits/a/albums/1/music/b";

struct Running {
    _dir: tempfile::TempDir,
    _tasks: tokio::task::JoinSet<()>,
    offers: mpsc::Sender<New>,
    asked: mpsc::UnboundedReceiver<String>,
}

fn running() -> Running {
    let dir = tempfile::tempdir().expect("dir");
    let target = dir.path().join("guests.sock");
    let (asked_tx, asked) = mpsc::unbounded_channel();
    let (offers, offers_rx) = mpsc::channel(1);
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(gateway(target.clone(), asked_tx));
    tasks.spawn(async move {
        let _ = serve(target, offers_rx, Own::new(Vec::new())).await;
    });
    Running {
        _dir: dir,
        _tasks: tasks,
        offers,
        asked,
    }
}

/// A browser asks for the song and for an address that is not a guest's, and
/// gets one whole and the other refused.
#[tokio::test]
async fn a_guest_gets_a_whole_song_and_nothing_else() {
    let mut run = running();
    let mut browser = Browser::connect(&run.offers).await;
    let mut got = browser.get(&[A_SONG, "/api/v1/albums"], usize::MAX).await;
    got.heads.sort_unstable();
    assert_eq!(got.heads, [(Some(1), Some(200)), (Some(2), Some(404))]);
    assert_eq!(got.song.len(), SONG);
    assert!(
        got.song
            .iter()
            .enumerate()
            .all(|(i, b)| *b == (i % 251) as u8)
    );
    let first = run.asked.recv().await.expect("asked");
    assert!(first.starts_with("get /api/v1/guest/visits/a/albums/1/music/b "));
    assert!(first.contains(&format!("x-zoomriya-guest: {}", browser.at.ip())));
    assert!(first.contains("user-agent: a browser"));
    assert!(
        run.asked.try_recv().is_err(),
        "the refused one went no further"
    );
}

/// One guest asks for much and stops reading, like a phone put away: the
/// others still get theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_guest_who_stops_reading_holds_up_nobody_else() {
    let run = running();
    let mut quiet = Browser::connect(&run.offers).await;
    let some = quiet.get(&[A_SONG; 6], 100_000).await;
    assert!(some.song.len() < SONG);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut other = Browser::connect(&run.offers).await;
    let got = tokio::time::timeout(Duration::from_secs(15), other.get(&[A_SONG], usize::MAX))
        .await
        .expect("not held up");
    assert_eq!(got.song.len(), SONG);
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
