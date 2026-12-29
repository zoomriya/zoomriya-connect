#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use iroh::{EndpointAddr, RelayMode, TransportAddr, endpoint::presets};
use tokio::net::UdpSocket;

fn a(s: &str) -> SocketAddrV4 {
    s.parse().expect("addr")
}

fn votes(from: u16, seen: &[&str]) -> Vec<(SocketAddrV4, u16)> {
    seen.iter().map(|s| (a(s), from)).collect()
}

#[test]
fn most_nodes_must_agree() {
    let same = votes(443, &["81.2.69.142:443"; 3]);
    assert_eq!(judge(&same, 443), Some(Seen::At(a("81.2.69.142:443"))));
    assert_eq!(judge(&same[..2], 443), None, "too few");
    let mut one_lies = same.clone();
    one_lies.extend(votes(443, &["91.198.174.192:9"]));
    assert_eq!(judge(&one_lies, 443), Some(Seen::At(a("81.2.69.142:443"))));
    let all_differ = votes(443, &["81.2.69.142:1", "81.2.69.143:1", "81.2.69.144:1"]);
    assert_eq!(judge(&all_differ, 443), None);
}

#[test]
fn a_port_for_every_destination_is_strict() {
    let v = votes(443, &["81.2.69.142:1", "81.2.69.142:2", "81.2.69.142:3"]);
    assert_eq!(
        judge(&v, 443),
        Some(Seen::Strict(a("81.2.69.142:1").ip().to_owned()))
    );
}

#[test]
fn from_another_port_only_when_the_router_keeps_ports() {
    let mut kept = votes(5000, &["81.2.69.142:5000"; 2]);
    kept.extend(votes(6000, &["81.2.69.142:6000"; 2]));
    assert_eq!(judge(&kept, 443), Some(Seen::At(a("81.2.69.142:443"))));
    // Changed but steady: iroh's own port cannot be known from this one.
    assert_eq!(judge(&votes(5000, &["81.2.69.142:61000"; 3]), 443), None);
}

async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![b"t".to_vec()])
        .bind_addr("127.0.0.1:0")
        .expect("addr")
        .bind()
        .await
        .expect("endpoint")
}

async fn reaches(from: &Endpoint, to: &Endpoint) -> bool {
    let at = to.bound_sockets().into_iter().filter(SocketAddr::is_ipv4);
    let to_addr = EndpointAddr::from_parts(to.id(), at.map(TransportAddr::Ip));
    let answering = async {
        let conn = to.accept().await?.await.ok()?;
        conn.closed().await;
        Some(())
    };
    let calling = async {
        let c = from.connect(to_addr, b"t").await.ok()?;
        c.close(0u32.into(), b"");
        Some(())
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(answering, calling).1.is_some()
    })
    .await
    .unwrap_or(false)
}

#[tokio::test]
async fn finds_the_address_while_iroh_keeps_working() {
    let (one, two) = (endpoint().await, endpoint().await);
    let port = ipv4_port(&one).expect("port");
    let mut l = Looker {
        test: servers(6).await,
        ..Looker::default()
    };
    let at = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let found = |shared| {
        Some(Found {
            seen: Seen::At(at),
            shared,
        })
    };
    let (looked, reached) = tokio::join!(l.look(port), reaches(&two, &one));
    assert_eq!(looked, Ok(found(false)));
    assert!(reached, "iroh still gets its packets");
    #[cfg(target_os = "linux")]
    {
        let (votes, reached) = tokio::join!(l.ask(Way::Share(port)), reaches(&two, &one));
        assert_eq!(judge(&votes.expect("votes"), port), Some(Seen::At(at)));
        assert!(reached, "iroh still gets its packets");
        l.touch(port);
        assert!(reaches(&two, &one).await);
        assert!(share::lost(1).await, "nothing is on port 1");
    }
}

/// The network changes at every moment of a question: iroh must always get
/// its socket back. Needs a network of its own (docs/testing.md).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "changes the network: run with unshare -Urn"]
async fn iroh_keeps_its_socket_when_the_network_changes() {
    let ip = |args: &str| {
        let ok = std::process::Command::new("ip")
            .args(args.split(' '))
            .status();
        assert!(ok.expect("ip").success(), "{args}");
    };
    ip("link set lo up");
    ip("link add name test0 type dummy");
    ip("link set test0 up");
    ip("addr add 10.9.0.1/24 dev test0");
    let one = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind_addr("0.0.0.0:0")
        .expect("addr")
        .bind()
        .await
        .expect("endpoint");
    let port = ipv4_port(&one).expect("port");
    // Never answers, so each question lasts its whole second.
    let silent = UdpSocket::bind("127.0.0.1:0").await.expect("silent");
    let SocketAddr::V4(node) = silent.local_addr().expect("addr") else {
        panic!("IPv4")
    };
    for n in 0..32u64 {
        let asking = tokio::spawn(async move { share::round(port, &[node]).await });
        tokio::time::sleep(Duration::from_millis(n * 55)).await;
        ip(&format!("addr add 10.9.{}.1/24 dev test0", n + 1));
        let _ = asking.await.expect("task");
        assert!(!share::lost(port).await, "after {} ms", n * 55);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn nobody_else_can_take_the_port() {
    let one = endpoint().await;
    let port = ipv4_port(&one).expect("port");
    let node = servers(1).await.remove(0).parse().expect("node");
    assert_eq!(share::round(port, &[node]).await.expect("round").len(), 1);
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).expect("s");
    s.set_reuse_address(true).expect("reuse");
    let at: SocketAddr = (Ipv4Addr::LOCALHOST, port).into();
    assert!(s.bind(&at.into()).is_err());
}

#[tokio::test]
async fn asks_beside_where_ports_cannot_be_shared() {
    let servers: Vec<_> = servers(3).await.iter().map(|n| a(n)).collect();
    let (answers, from) = beside::round(&servers).await.expect("round");
    let votes: Vec<_> = answers.iter().map(|(_, seen)| (*seen, from)).collect();
    assert_ne!(from, 443);
    assert_eq!(judge(&votes, 443), Some(Seen::At(a("127.0.0.1:443"))));
}

fn stun_reply(q: &ask::Question, attributes: &[u8]) -> Vec<u8> {
    let mut p = vec![1, 1];
    p.extend((attributes.len() as u16).to_be_bytes());
    p.extend(&q.packet[4..20]);
    p.extend(attributes);
    p
}

/// 81.2.69.142:443, hidden (XOR-MAPPED-ADDRESS) and plain (MAPPED-ADDRESS).
const HIDDEN: [u8; 12] = [0, 0x20, 0, 8, 0, 1, 0x20, 0xa9, 0x70, 0x10, 0xe1, 0xcc];
const PLAIN: [u8; 12] = [0, 1, 0, 8, 0, 1, 1, 0xbb, 81, 2, 69, 142];

#[test]
fn stun_answers_are_read_and_others_left() {
    let q = ask::Question::new().expect("question");
    assert_eq!(q.packet.len(), 20);
    let seen = |attributes: &[u8]| q.answer(&stun_reply(&q, attributes));
    let ours = Some(a("81.2.69.142:443"));
    assert_eq!(seen(&HIDDEN), ours);
    assert_eq!(seen(&PLAIN), ours);
    // A router rewrote the plain one: the hidden one counts.
    let mut rewritten = PLAIN;
    rewritten[8..].copy_from_slice(&[192, 168, 1, 20]);
    assert_eq!(seen(&[rewritten, HIDDEN].concat()), ours);
    // Something else first, 5 bytes filled up to 8.
    let other = [0x80, 0x22, 0, 5, b'a', b'b', b'c', b'd', b'e', 0, 0, 0];
    assert_eq!(seen(&[&other[..], &HIDDEN].concat()), ours);
    assert_eq!(seen(&[]), None);

    let good = stun_reply(&q, &HIDDEN);
    let other = ask::Question::new().expect("other");
    assert_eq!(other.answer(&good), None, "another question's");
    let mut refused = good.clone();
    refused[1] = 0x11;
    let mut too_long = good.clone();
    too_long[23] = 200;
    for bad in [&b""[..], &good[..19], &good[..30], &refused, &too_long] {
        assert_eq!(q.answer(bad), None);
    }
    // No panic, whatever comes.
    for n in 0..good.len() {
        for b in [0, 1, 0x7f, 0xff] {
            let mut p = good.clone();
            p[n] = b;
            let _ = q.answer(&p);
        }
    }
}

/// STUN servers on this machine.
async fn servers(n: usize) -> Vec<String> {
    let mut out = Vec::new();
    for _ in 0..n {
        let s = UdpSocket::bind("127.0.0.1:0").await.expect("server");
        out.push(s.local_addr().expect("addr").to_string());
        tokio::spawn(async move {
            let mut b = [0u8; 512];
            while let Ok((20, SocketAddr::V4(f))) = s.recv_from(&mut b).await {
                let mut r = vec![1, 1, 0, 12];
                r.extend(&b[4..20]);
                r.extend([0, 1, 0, 8, 0, 1]);
                r.extend(f.port().to_be_bytes());
                r.extend(f.ip().octets());
                let _ = s.send_to(&r, f).await;
            }
        });
    }
    out
}

/// A socket of our own gets its address, and its port is kept open.
#[test]
fn an_own_socket_asks_too() {
    let servers: Vec<_> = (11..=18)
        .map(|n| SocketAddrV4::new(Ipv4Addr::new(81, 2, 69, n), 3478))
        .collect();
    let mut own = own::Own::new(servers);
    let now = std::time::Instant::now();
    let (out, _) = own.poll(now, 443);
    assert_eq!(out.len(), 8);
    for (to, packet) in &out {
        let mut p = vec![1, 1, 0, 12];
        p.extend(&packet[4..20]);
        p.extend(HIDDEN);
        assert!(own.receive(SocketAddr::V4(*to), &p, 443));
        assert!(!own.receive(SocketAddr::V4(*to), &p, 443), "once only");
    }
    let (touch, _) = own.poll(now, 443);
    assert_eq!(own.seen(), Some(Seen::At(a("81.2.69.142:443"))));
    assert_eq!(touch.len(), 1);
    assert!(own.poll(now + KEEP_OPEN / 2, 443).0.is_empty());
    assert_eq!(own.poll(now + KEEP_OPEN, 443).0.len(), 1);
}

#[test]
fn a_changed_but_steady_port_is_no_failure_in_a_check() {
    let mut v = votes(5000, &["81.2.69.142:61000"; 5]);
    v.extend(votes(6000, &["81.2.69.142:61001"; 2]));
    assert_eq!(judge_a_round(&v), Some(Seen::At(a("81.2.69.142:61000"))));
    let strict = votes(5000, &["81.2.69.142:1", "81.2.69.142:2", "81.2.69.142:3"]);
    assert!(matches!(judge_a_round(&strict), Some(Seen::Strict(_))));
    assert_eq!(judge_a_round(&[]), None);
}

/// By hand: the address iroh's own port gets here, as STUN servers see it.
#[tokio::test]
#[ignore = "asks real STUN servers"]
async fn irohs_address_on_this_network() {
    let ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind_addr("0.0.0.0:0")
        .expect("addr")
        .bind()
        .await
        .expect("endpoint");
    let port = ipv4_port(&ep).expect("port");
    let found = Looker::default().look(port).await.expect("socket");
    let found = found.expect("an address");
    let kept = found.seen.at().is_some_and(|a| a.port() == port);
    println!(
        "strict: {}, port kept: {kept}, asked from iroh's port: {}",
        found.seen.at().is_none(),
        found.shared
    );
}

/// The TTL itself was checked on a real network (docs/testing.md).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn opening_packets_leave_from_irohs_port() {
    let (one, two) = (endpoint().await, endpoint().await);
    let port = ipv4_port(&one).expect("port");
    let other = std::net::UdpSocket::bind("127.0.0.1:0").expect("other");
    let SocketAddr::V4(to) = other.local_addr().expect("addr") else {
        panic!("IPv4")
    };
    other
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("timeout");
    let mut buf = [0u8; 16];
    assert!(opening::open(&one, &[to]));
    let (n, from) = other.recv_from(&mut buf).expect("arrives");
    assert_eq!((n, from.port()), (1, port));
    assert!(reaches(&two, &one).await, "iroh still works");
}
