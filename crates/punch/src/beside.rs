//! Asking from another port than iroh's, on any system.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
};

use anyhow::Result;
use tokio::net::UdpSocket;

use crate::ask::{LARGEST, Question, WAIT};

/// Each: the server, and the address it saw.
pub type Answers = Vec<(SocketAddrV4, SocketAddrV4)>;

/// Asks `servers` at once from one new port. The answers, and that port.
pub async fn round(servers: &[SocketAddrV4]) -> Result<(Answers, u16)> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let port = socket.local_addr()?.port();
    let mut open = HashMap::new();
    for s in servers {
        let q = Question::new()?;
        if socket.send_to(&q.packet, s).await.is_ok() {
            open.insert(*s, q);
        }
    }
    let mut answers = Vec::new();
    let _ = tokio::time::timeout(WAIT, async {
        let mut buf = [0u8; LARGEST];
        while !open.is_empty() {
            // Windows reports an earlier packet's failure here: not the end.
            let Ok((n, SocketAddr::V4(from))) = socket.recv_from(&mut buf).await else {
                tokio::task::yield_now().await;
                continue;
            };
            if let Some(a) = open.get(&from).and_then(|q| q.answer(&buf[..n])) {
                open.remove(&from);
                answers.push((from, a));
            }
        }
    })
    .await;
    Ok((answers, port))
}
