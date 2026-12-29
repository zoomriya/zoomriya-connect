//! Asking from iroh's own port while iroh uses it (Linux).
//!
//! Linux lets two sockets have one port when both allow it, and gives a
//! packet to the one connected to its sender. So each question gets a socket
//! connected to its node: only that node's answers come here, and everything
//! else stays iroh's.
//!
//! iroh has no option for this (1.7), so its socket is found among this
//! process's own. Sharing is allowed only while the questions' sockets are
//! made, so no other program can join in.
//!
//! iroh opens its socket anew 250 ms after the network changes, and that
//! fails while a question holds the port, for good. So questions are asked
//! only once the network has been steady for longer, and dropped as soon as
//! it changes.

use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    os::fd::{BorrowedFd, OwnedFd},
    time::Duration,
};

use anyhow::{Context, Result};
use socket2::{Domain, MsgHdr, SockAddr, SockRef, Socket, Type};
use tokio::{net::UdpSocket, task::JoinSet};

use crate::{
    ask::{LARGEST, Question, WAIT},
    beside::Answers,
};

/// Longer than iroh's wait after a change.
const STEADY: Duration = Duration::from_millis(600);
/// How often the network is looked at during questions: well within iroh's
/// wait.
const WATCH: Duration = Duration::from_millis(25);

/// This machine's addresses and routes, to see them change.
fn network() -> Vec<Option<String>> {
    // Through /proc/self: the box's unit hides /proc/net (ProcSubset=pid).
    ["fib_trie", "route", "if_inet6"]
        .iter()
        .map(|f| std::fs::read_to_string(format!("/proc/self/net/{f}")).ok())
        .collect()
}

/// Whether iroh is left without its socket. Checked twice: iroh closes it
/// for a moment whenever it opens a new one.
pub async fn lost(port: u16) -> bool {
    for _ in 0..2 {
        if !matches!(socket_on(port), Ok(None)) {
            return false;
        }
        tokio::time::sleep(STEADY).await;
    }
    true
}

/// Sends a question from iroh's own socket and does not wait for the answer.
pub fn touch(port: u16, server: SocketAddrV4) -> Result<()> {
    let fd = socket_on(port)?.context("iroh's socket was not found")?;
    SockRef::from(&fd).send_to(&Question::new()?.packet, &SocketAddr::V4(server).into())?;
    Ok(())
}

/// Sends one byte to each of `to` from iroh's own socket, to pass no more
/// than `hops` routers. Only these packets: iroh's own keep their TTL. How
/// many were sent.
pub fn send_short(port: u16, to: &[SocketAddrV4], hops: u8) -> Result<usize> {
    let fd = socket_on(port)?.context("iroh's socket was not found")?;
    let ttl = ttl_message(hops);
    let sent = to.iter().filter(|a| {
        let addr = SockAddr::from(**a);
        let byte = [std::io::IoSlice::new(&[0])];
        let message = MsgHdr::new()
            .with_addr(&addr)
            .with_buffers(&byte)
            .with_control(&ttl);
        SockRef::from(&fd).sendmsg(&message, 0).is_ok()
    });
    Ok(sent.count())
}

/// The control message that sets one packet's TTL (ip(7), cmsg(3)): its
/// length as a `size_t`, the level IPPROTO_IP, the type IP_TTL, the value,
/// filled up to a whole `size_t`.
fn ttl_message(hops: u8) -> Vec<u8> {
    const IPPROTO_IP: i32 = 0;
    const IP_TTL: i32 = 2;
    let word = size_of::<usize>();
    let mut m = (word + 12).to_ne_bytes().to_vec();
    m.extend(IPPROTO_IP.to_ne_bytes());
    m.extend(IP_TTL.to_ne_bytes());
    m.extend(i32::from(hops).to_ne_bytes());
    m.resize(m.len().next_multiple_of(word), 0);
    m
}

/// Allows sharing the port until dropped.
struct Shared(OwnedFd);

impl Shared {
    fn allow(port: u16) -> Result<Self> {
        let fd = socket_on(port)?.context("iroh's socket was not found")?;
        SockRef::from(&fd).set_reuse_address(true)?;
        Ok(Self(fd))
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let _ = SockRef::from(&self.0).set_reuse_address(false);
    }
}

/// This process's IPv4 UDP socket on `port` that is connected to nobody:
/// iroh's.
fn socket_on(port: u16) -> Result<Option<OwnedFd>> {
    for entry in std::fs::read_dir("/proc/self/fd")? {
        let Ok(entry) = entry else { continue };
        let is_socket = std::fs::read_link(entry.path())
            .is_ok_and(|to| to.to_string_lossy().starts_with("socket:"));
        let Some(n) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        if !is_socket {
            continue;
        }
        let Some(fd) = own_copy(n) else { continue };
        let s = SockRef::from(&fd);
        let ours = s.r#type().is_ok_and(|t| t == Type::DGRAM)
            && s.local_addr()
                .ok()
                .and_then(|a| a.as_socket_ipv4())
                .is_some_and(|a| a.port() == port)
            && s.peer_addr().is_err();
        if ours {
            return Ok(Some(fd));
        }
    }
    Ok(None)
}

/// A copy of this process's file descriptor `n`, if it is open.
#[allow(unsafe_code)]
fn own_copy(n: i32) -> Option<OwnedFd> {
    if n < 0 {
        return None;
    }
    // SAFETY: borrowed only for the copy on this line, and never -1. If `n`
    // was closed meanwhile the copy fails; if it was reused, the copy is of
    // another open file, which the caller checks before using it.
    unsafe { BorrowedFd::borrow_raw(n) }
        .try_clone_to_owned()
        .ok()
}

fn connected(port: u16, server: SocketAddrV4) -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    s.set_nonblocking(true)?;
    s.set_reuse_address(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    s.connect(&SocketAddr::V4(server).into())?;
    Ok(UdpSocket::from_std(s.into())?)
}

/// Asks `servers` at once from `port`, which iroh is using. Nothing is asked,
/// or no more answers come, when the network changes.
pub async fn round(port: u16, servers: &[SocketAddrV4]) -> Result<Answers> {
    let steady = network();
    tokio::time::sleep(STEADY).await;
    anyhow::ensure!(network() == steady, "the network is changing");
    let sockets: Vec<_> = {
        let _shared = Shared::allow(port)?;
        servers
            .iter()
            .map(|n| connected(port, *n).map(|s| (*n, s)))
            .collect::<Result<_>>()?
    };
    let mut asking = JoinSet::new();
    for (server, socket) in sockets {
        asking.spawn(async move {
            let q = Question::new().ok()?;
            socket.send(&q.packet).await.ok()?;
            let mut buf = [0u8; LARGEST];
            tokio::time::timeout(WAIT, async {
                loop {
                    let n = socket.recv(&mut buf).await.ok()?;
                    if let Some(a) = q.answer(&buf[..n]) {
                        return Some((server, a));
                    }
                }
            })
            .await
            .ok()?
        });
    }
    let mut answers = Vec::new();
    let mut watch = tokio::time::interval(WATCH);
    loop {
        tokio::select! {
            a = asking.join_next() => match a {
                Some(a) => answers.extend(a.ok().flatten()),
                None => break,
            },
            _ = watch.tick() => if network() != steady {
                // Closes the sockets before it returns.
                asking.shutdown().await;
                break;
            },
        }
    }
    Ok(answers)
}
