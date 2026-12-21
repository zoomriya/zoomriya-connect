//! The apps' side of the link, shared by the laptop app and the phone app:
//! finding the box on the home network, pairing, and streams to the box over
//! iroh, pinned to the box key. No ZOOMRIYA server is involved.
//!
//! | Module | What |
//! |---|---|
//! | [`find`] | The boxes announcing themselves on the home network |
//! | [`dht`] | The box's sealed record in the BitTorrent DHT, for finding it from away |
//! | [`device`] | The device key, which vouches for the link key |
//! | [`pair`] | Pairing a laptop with the short code |
//! | [`client`] | The connection to a paired box, and streams to its web servers |
//! | [`endpoint_via`] | The endpoint reaching the box's own relay through Tor |

pub mod client;
pub mod device;
pub mod dht;
pub mod find;
pub mod pair;

use iroh::{
    Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl,
    endpoint::{Connection, presets},
};
use tokio::sync::watch;
use zoomriya_keys::SecretKey;
use zoomriya_proto::link::LINK_ALPN;

/// Chooses the encryption library for the whole program, once, at its start:
/// the same one iroh uses, whose key exchange also holds against quantum
/// computers (X25519MLKEM768).
pub fn use_crypto() {
    let _ = iroh_relay::tls::default_provider()
        .as_ref()
        .clone()
        .install_default();
}

/// An iroh endpoint for talking to the box: the device's link key, no relay.
pub async fn endpoint(link: SecretKey) -> anyhow::Result<Endpoint> {
    Ok(Endpoint::builder(presets::Minimal)
        .secret_key(link)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await?)
}

/// The box's own relay, reached through Tor.
#[derive(Debug, Clone)]
pub struct Relay {
    /// Its address for iroh.
    pub url: RelayUrl,
    /// Goes up each time a way through Tor to it opens.
    pub ready: watch::Receiver<u64>,
}

/// Connects to the box at `to`, through `relay` too.
///
/// iroh keeps what waits for the relay for 3 s only, and Tor takes longer to
/// open. The first packets are then lost, and QUIC repeats them seconds
/// later. So this starts again the moment the way through Tor is open.
pub async fn connect_through(
    ep: &Endpoint,
    to: EndpointAddr,
    relay: &Relay,
) -> anyhow::Result<Connection> {
    let to = to.with_relay_url(relay.url.clone());
    let mut ready = relay.ready.clone();
    loop {
        let opened = *ready.borrow_and_update();
        tokio::select! {
            r = ep.connect(to.clone(), LINK_ALPN) => match r {
                Ok(c) => return Ok(c),
                // Not open yet: wait for Tor. The caller limits the time.
                Err(_) if opened == 0 && ready.changed().await.is_ok() => {}
                Err(e) => return Err(e.into()),
            },
            Ok(()) = ready.changed() => {}
        }
    }
}

/// The endpoint reaching the box's relay through `proxy`, a
/// [`zoomriya_tor::proxy`] for that onion address only, which tells `ready`
/// when a way is open.
pub async fn endpoint_via(
    link: SecretKey,
    onion: &str,
    proxy: std::net::SocketAddr,
    ready: watch::Receiver<u64>,
) -> anyhow::Result<(Endpoint, Relay)> {
    anyhow::ensure!(onion_ok(onion), "not an onion address");
    let url: RelayUrl = format!("http://{onion}").parse()?;
    let proxy = ::url::Url::parse(&format!("http://{proxy}"))?;
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(link)
        .relay_mode(RelayMode::Custom(RelayMap::from(url.clone())))
        .proxy_url(proxy)
        .bind()
        .await?;
    Ok((ep, Relay { url, ready }))
}

/// Whether `s` is a version 3 onion address: 56 letters and digits, then
/// `.onion`.
pub fn onion_ok(s: &str) -> bool {
    s.strip_suffix(".onion").is_some_and(|name| {
        name.len() == 56
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn onion_addresses() {
        let good = format!("{}.onion", "a".repeat(55) + "d");
        assert!(super::onion_ok(&good));
        assert!(!super::onion_ok("example.com"));
        assert!(!super::onion_ok(&format!("{}.onion", "a".repeat(55))));
        assert!(!super::onion_ok(&format!("{}.onion", "A".repeat(56))));
        assert!(!super::onion_ok(&format!("x.{}.onion", "a".repeat(56))));
    }
}
