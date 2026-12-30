//! A lost direct path comes back within seconds, not at iroh's next look a
//! minute later. The laptop is a process of its own, so it can stand still
//! as a computer short of memory does: long enough for the box to give up
//! the direct path, not the relay's.
#![cfg(target_os = "linux")]
#![allow(clippy::expect_used)]

use std::{
    io::{BufRead, BufReader, Lines},
    net::Ipv4Addr,
    process::{Child, ChildStdout, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use iroh::{Endpoint, RelayMap, RelayMode, RelayUrl, SecretKey, endpoint::presets};
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use zoomriya_link::{
    Relay,
    client::{Client, Known},
};
use zoomriya_proto::link::LINK_ALPN;

/// Set for the process that is the laptop: the relay's address, and the box's key.
const LAPTOP: &str = "ZOOMRIYA_TEST_LAPTOP";
/// iroh gives up a silent direct path after 15 s, the relay's after 30 s.
const STANDS_STILL: Duration = Duration::from_secs(20);

async fn endpoint(relay: &RelayUrl) -> Endpoint {
    zoomriya_link::use_crypto();
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .relay_mode(RelayMode::Custom(RelayMap::from(relay.clone())))
        .alpns(vec![LINK_ALPN.to_vec()])
        .bind()
        .await
        .expect("endpoint")
}

/// Not a test by itself: the laptop, when the test below starts it. Says
/// every change of its path, and `gone` should the connection end.
#[tokio::test(flavor = "multi_thread")]
async fn the_laptop() {
    let Ok(told) = std::env::var(LAPTOP) else {
        return;
    };
    let (url, key) = told.split_once(' ').expect("relay and key");
    let url: RelayUrl = url.parse().expect("relay");
    let through = Relay {
        url: url.clone(),
        ready: tokio::sync::watch::channel(1).1,
    };
    // As away from home: through the relay first, then a direct path too.
    let client = Client::new(
        endpoint(&url).await,
        key.parse().expect("key"),
        Known::default(),
        Some(through),
        Arc::new(|_| true),
    )
    .with_servers(Vec::new());
    let conn = client.connection().await.expect("connected");
    let mut last = None;
    while conn.close_reason().is_none() {
        let now = client.path();
        if last.replace(now) != Some(now) {
            println!("\npath {}", now.as_str());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("\npath gone");
}

struct Laptop {
    process: Child,
    says: Lines<BufReader<ChildStdout>>,
}

impl Laptop {
    fn signal(&self, name: &str) {
        let done = Command::new("kill")
            .args([name, &self.process.id().to_string()])
            .status();
        assert!(done.expect("kill").success());
    }

    /// Waits until its path is `path`: how long that took.
    fn until(&mut self, path: &str) -> Duration {
        let start = Instant::now();
        for line in self.says.by_ref() {
            let line = line.expect("line");
            assert_ne!(line, "path gone", "the same connection goes on");
            if line.strip_prefix("path ") == Some(path) {
                return start.elapsed();
            }
        }
        panic!("the laptop ended");
    }
}

impl Drop for Laptop {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_direct_path_comes_back_at_once() {
    let mut cfg = ServerConfig::default();
    cfg.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
    let relay = Server::spawn(cfg).await.expect("relay");
    let url: RelayUrl = format!("http://{}", relay.http_addr().expect("address"))
        .parse()
        .expect("url");
    let the_box = endpoint(&url).await;
    let key = the_box.id();
    tokio::spawn(async move {
        while let Some(incoming) = the_box.accept().await {
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else { return };
                // Keeps every stream open, as the box does the control stream.
                let mut streams = Vec::new();
                while let Ok(s) = conn.accept_bi().await {
                    streams.push(s);
                }
            });
        }
    });

    let mut process = Command::new(std::env::current_exe().expect("this test"))
        .args(["the_laptop", "--exact", "--nocapture"])
        .env(LAPTOP, format!("{url} {key}"))
        .stdout(Stdio::piped())
        .spawn()
        .expect("the laptop");
    let says = BufReader::new(process.stdout.take().expect("output")).lines();
    let mut laptop = Laptop { process, says };
    let took = tokio::task::spawn_blocking(move || {
        laptop.until("direct");
        // The first looks for paths are over.
        std::thread::sleep(Duration::from_secs(6));
        laptop.signal("-STOP");
        std::thread::sleep(STANDS_STILL);
        laptop.signal("-CONT");
        laptop.until("relay");
        laptop.until("direct")
    })
    .await
    .expect("the laptop");
    println!("direct again after {took:?}");
    assert!(took < Duration::from_secs(12), "only after {took:?}");
}
