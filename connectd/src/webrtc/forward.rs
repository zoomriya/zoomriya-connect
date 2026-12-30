//! A guest's request to the gateway, and its answer back.

use super::*;

/// One request from a guest.
#[derive(Debug, Deserialize)]
pub(super) struct Request {
    pub(super) id: u32,
    pub(super) method: String,
    pub(super) path: String,
    #[serde(default)]
    pub(super) body: Option<String>,
}

/// The start of an answer.
#[derive(Debug, Serialize)]
pub(super) struct Head {
    pub(super) id: u32,
    pub(super) status: u16,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) length: Option<u64>,
}

pub(super) fn head(id: u32, status: u16) -> Head {
    Head {
        id,
        status,
        kind: String::new(),
        length: Some(0),
    }
}

/// Whether a guest may ask for this.
pub(super) fn allowed(method: &str, path: &str) -> bool {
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
pub(super) struct Up {
    pub(super) session: u64,
    pub(super) request: u32,
    pub(super) what: What,
}

pub(super) enum What {
    Head(Head),
    /// Part of the answer, and the room it takes.
    Chunk(Bytes, OwnedSemaphorePermit),
    End,
}

/// The way back to one guest's connection, for one request.
pub(super) struct Back {
    pub(super) session: u64,
    pub(super) request: u32,
    pub(super) room: Arc<Semaphore>,
    pub(super) up: mpsc::Sender<Up>,
}

impl Back {
    async fn tell(&self, what: What) -> Result<()> {
        let up = Up {
            session: self.session,
            request: self.request,
            what,
        };
        self.up.send(up).await.context("the guests' loop ended")
    }
}

/// Passes one request on, and its answer back.
pub(super) async fn forward(
    target: Arc<PathBuf>,
    r: Request,
    agent: String,
    from: Option<IpAddr>,
    back: Back,
) {
    let mut began = false;
    if let Err(e) = send(&target, r, &agent, from, &back, &mut began).await {
        debug!("guest's request: {e:#}");
        if !began {
            let _ = back.tell(What::Head(head(back.request, 502))).await;
        }
    }
    let _ = back.tell(What::End).await;
}

async fn send(
    target: &std::path::Path,
    r: Request,
    agent: &str,
    from: Option<IpAddr>,
    back: &Back,
    began: &mut bool,
) -> Result<()> {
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
    let head = Head {
        id: back.request,
        status: res.status().as_u16(),
        kind: get(hyper::header::CONTENT_TYPE)
            .unwrap_or_default()
            .to_owned(),
        length: get(hyper::header::CONTENT_LENGTH).and_then(|l| l.parse().ok()),
    };
    back.tell(What::Head(head)).await?;
    *began = true;
    let mut body = res.into_body();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        for part in data.chunks(CHUNK) {
            // Waits here while too much is on its way to this guest.
            let size = part.len().max(LEAST) as u32;
            let room = back.room.clone().acquire_many_owned(size).await?;
            back.tell(What::Chunk(data.slice_ref(part), room)).await?;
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
