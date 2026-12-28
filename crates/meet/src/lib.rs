//! Small sealed messages through public Nostr servers: how two sides that
//! are not connected yet find each other.
//!
//! | Who | What they leave there |
//! |---|---|
//! | A paired device and the box | Their addresses ([`zoomriya_keys::meet`](../zoomriya_keys/meet)) |
//! | A guest's browser and the box | WebRTC's offer and answer ([`zoomriya_keys::guest`](../zoomriya_keys/guest)) |
//!
//! Nostr servers pass small public messages to whoever asked for their
//! topic. Ours are sealed before they get here, "ephemeral" (servers pass
//! them on and do not keep them), and signed with a key made for that one
//! message. Several servers are used at once, so one may be down or refuse.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use k256::schnorr::{SigningKey, signature::hazmat::PrehashSigner};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::{
    Connector, connect_async_tls_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use tracing::debug;

/// Our kind of message, in Nostr's "ephemeral" range (20000 to 29999).
pub const KIND: u64 = 23_717;
/// Public servers that pass our messages on, checked 28 December 2026. The
/// guests' viewer page uses the same ones.
pub const SERVERS: [&str; 5] = [
    "wss://relay.snort.social",
    "wss://relay.nostr.com",
    "wss://relay.primal.net",
    "wss://nostr.21crypto.ch",
    "wss://offchain.pub",
];
/// The largest message read: an offer is about 3 KB.
const LARGEST: usize = 32 * 1024;
const CONNECT: Duration = Duration::from_secs(15);
const PING: Duration = Duration::from_secs(30);

/// TLS for the servers, trusting the usual certificate authorities.
pub fn tls() -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Ok(Arc::new(
        rustls::ClientConfig::builder_with_provider(iroh_relay::tls::default_provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

/// A signed message with `content` for `topic`.
pub fn message(topic: &str, content: &str, now: u64) -> Result<Value> {
    let key = loop {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random numbers: {e}"))?;
        // All but a few of 2^256 numbers are keys.
        if let Ok(k) = SigningKey::from_slice(&b) {
            break k;
        }
    };
    let hex = |b: &[u8]| data_encoding::HEXLOWER.encode(b);
    let public = hex(&key.verifying_key().to_bytes());
    let tags = json!([["t", topic]]);
    let signed = serde_json::to_vec(&json!([0, public, now, KIND, tags, content]))?;
    let id = Sha256::digest(&signed);
    let sig = key
        .sign_prehash(&id)
        .map_err(|e| anyhow::anyhow!("signing: {e}"))?;
    Ok(json!({
        "id": hex(&id),
        "pubkey": public,
        "created_at": now,
        "kind": KIND,
        "tags": tags,
        "content": content,
        "sig": hex(&sig.to_bytes()),
    }))
}

/// `message`, as the servers take it.
pub fn event(topic: &str, content: &str, now: u64) -> Result<String> {
    Ok(json!(["EVENT", message(topic, content, now)?]).to_string())
}

/// Stays connected to `server`: asks for `topics`, passes on what arrives,
/// and sends what comes from `out`. Counts itself in `up` while connected.
pub async fn keep(
    server: String,
    tls: Arc<rustls::ClientConfig>,
    mut topics: watch::Receiver<Vec<String>>,
    got: mpsc::Sender<String>,
    out: broadcast::Sender<String>,
    up: watch::Sender<usize>,
) {
    let mut wait = 2;
    loop {
        let began = std::time::Instant::now();
        if let Err(e) = once(&server, tls.clone(), &mut topics, &got, &out, &up).await {
            debug!(%server, "public server: {e:#}");
        }
        if began.elapsed() > Duration::from_secs(60) {
            wait = 2;
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(300);
    }
}

/// Counts one connection for as long as it lives.
struct Up<'a>(&'a watch::Sender<usize>);

impl<'a> Up<'a> {
    fn new(up: &'a watch::Sender<usize>) -> Self {
        up.send_modify(|n| *n += 1);
        Self(up)
    }
}

impl Drop for Up<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

async fn once(
    server: &str,
    tls: Arc<rustls::ClientConfig>,
    topics: &mut watch::Receiver<Vec<String>>,
    got: &mpsc::Sender<String>,
    out: &broadcast::Sender<String>,
    up: &watch::Sender<usize>,
) -> Result<()> {
    let limits = WebSocketConfig::default()
        .max_message_size(Some(LARGEST))
        .max_frame_size(Some(LARGEST));
    let (mut ws, _) = tokio::time::timeout(
        CONNECT,
        connect_async_tls_with_config(server, Some(limits), true, Some(Connector::Rustls(tls))),
    )
    .await
    .context("no answer")??;
    let mut out = out.subscribe();
    let _up = Up::new(up);
    debug!(%server, "connected to a public server");
    let mut ask = true;
    let mut ping = tokio::time::interval(PING);
    let mut heard = std::time::Instant::now();
    loop {
        if ask {
            let filter = json!({"kinds": [KIND], "#t": *topics.borrow_and_update()});
            ws.send(Message::text(json!(["REQ", "ours", filter]).to_string()))
                .await?;
            ask = false;
        }
        tokio::select! {
            m = ws.next() => {
                heard = std::time::Instant::now();
                match m.context("closed")?? {
                    Message::Text(t) => {
                        let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                        match v[0].as_str() {
                            Some("EVENT") => if let Some(c) = v[2]["content"].as_str() {
                                // A flood is dropped here, not queued.
                                let _ = got.try_send(c.to_owned());
                            },
                            Some("OK") if v[2] == json!(false) => {
                                debug!(%server, "refused a message: {}", v[3]);
                            }
                            Some("CLOSED") => anyhow::bail!("refused: {}", v[2]),
                            _ => {}
                        }
                    }
                    Message::Close(_) => anyhow::bail!("closed"),
                    _ => {}
                }
            }
            m = out.recv() => match m {
                Ok(m) => ws.send(Message::text(m)).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => return Err(e.into()),
            },
            r = topics.changed() => { r?; ask = true; }
            _ = ping.tick() => {
                anyhow::ensure!(heard.elapsed() < PING * 3, "silent");
                ws.send(Message::Ping(Vec::new().into())).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::schnorr::{Signature, VerifyingKey, signature::hazmat::PrehashVerifier};

    #[test]
    fn messages_are_signed_as_nostr_wants() {
        let m = message("abc", "a \"quoted\" word", 1_800_000_000).expect("message");
        let hex = |v: &Value| {
            data_encoding::HEXLOWER
                .decode(v.as_str().expect("text").as_bytes())
                .expect("hex")
        };
        let signed = format!(
            r#"[0,{},1800000000,{KIND},[["t","abc"]],"a \"quoted\" word"]"#,
            m["pubkey"]
        );
        let id = Sha256::digest(signed.as_bytes());
        assert_eq!(hex(&m["id"]), id.to_vec());
        let key = VerifyingKey::from_slice(&hex(&m["pubkey"])).expect("key");
        let sig = Signature::try_from(hex(&m["sig"]).as_slice()).expect("sig");
        key.verify_prehash(&id, &sig).expect("signature");
        assert_ne!(
            m["pubkey"],
            message("abc", "x", 1).expect("other")["pubkey"]
        );
    }
}
