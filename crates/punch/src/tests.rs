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

#[test]
fn answers_are_read_and_others_left() {
    let q = ask::Question::new().expect("question");
    let tag = q.packet[q.packet.len() - 11..q.packet.len() - 7].to_vec();
    let mut p = b"d2:ip6:\x51\x02\x45\x8e\x01\xbb1:rd2:id20:aaaaaaaaaaaaaaaaaaaa5:nodes26:bbbbbbbbbbbbbbbbbbbb\x5b\xc6\xae\xc0\x1a\xe1e1:t4:".to_vec();
    p.extend(&tag);
    p.extend(b"1:y1:re");
    let got = q.answer(&p).expect("answer");
    assert_eq!(got.seen, Some(a("81.2.69.142:443")));
    assert_eq!(got.nodes, vec![a("91.198.174.192:6881")]);
    assert_eq!(ask::Question::new().expect("other").answer(&p), None);
    for bad in [&b""[..], b"d", b"i1e", &p[..p.len() - 3], b"\xff\xfe"] {
        assert_eq!(q.answer(bad), None);
    }
}

#[test]
fn hostile_packets_are_harmless() {
    let q = ask::Question::new().expect("question");
    let nested = [&b"d1:a"[..], &[b'l'; 2000]].concat();
    let huge = b"d99999999999999999999999:a".to_vec();
    let past_the_end = b"d1:t999:abc".to_vec();
    for bad in [
        nested,
        huge,
        past_the_end,
        vec![b'd'; 2048],
        b"d1:aee".to_vec(),
    ] {
        assert_eq!(q.answer(&bad), None);
    }
    // What we do not know is skipped, however it is nested.
    let mut p = b"d1:ald1:bi-5eee2:ip6:\x51\x02\x45\x8e\x01\xbb1:t4:".to_vec();
    p.extend(&q.packet[q.packet.len() - 11..q.packet.len() - 7]);
    p.extend(b"e");
    assert_eq!(
        q.answer(&p).and_then(|a| a.seen),
        Some(a("81.2.69.142:443"))
    );
}

/// DHT nodes on this machine.
async fn nodes(n: usize) -> Vec<String> {
    let mut out = Vec::new();
    for _ in 0..n {
        let s = UdpSocket::bind("127.0.0.1:0").await.expect("node");
        out.push(s.local_addr().expect("addr").to_string());
        tokio::spawn(async move {
            let mut b = [0u8; 512];
            while let Ok((n, SocketAddr::V4(f))) = s.recv_from(&mut b).await {
                let mut r = b"d2:ip6:".to_vec();
                r.extend(f.ip().octets());
                r.extend(f.port().to_be_bytes());
                r.extend(b"1:rd2:id20:aaaaaaaaaaaaaaaaaaaae1:t4:");
                r.extend(&b[n - 11..n - 7]);
                r.extend(b"1:y1:re");
                let _ = s.send_to(&r, f).await;
            }
        });
    }
    out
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
    let mut l = Looker::new(nodes(6).await);
    l.any_addr = true;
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
    let node = nodes(1).await.remove(0).parse().expect("node");
    assert_eq!(share::round(port, &[node]).await.expect("round").len(), 1);
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).expect("s");
    s.set_reuse_address(true).expect("reuse");
    let at: SocketAddr = (Ipv4Addr::LOCALHOST, port).into();
    assert!(s.bind(&at.into()).is_err());
}

#[tokio::test]
async fn asks_beside_where_ports_cannot_be_shared() {
    let nodes: Vec<SocketAddrV4> = nodes(3)
        .await
        .iter()
        .map(|n| n.parse().expect("node"))
        .collect();
    let (answers, from) = beside::round(&nodes).await.expect("round");
    let votes: Vec<_> = answers
        .iter()
        .filter_map(|(_, a)| a.seen.map(|s| (s, from)))
        .collect();
    assert_ne!(from, 443);
    assert_eq!(judge(&votes, 443), Some(Seen::At(a("127.0.0.1:443"))));
}
