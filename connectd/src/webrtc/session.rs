//! One guest: their data channel, their requests, and what waits for them.

use super::{
    forward::{Back, head},
    *,
};

/// A frame waiting for the data channel, and the room it takes until sent.
pub(super) struct Frame {
    binary: bool,
    bytes: Vec<u8>,
    _room: Option<OwnedSemaphorePermit>,
}

pub(super) struct Session {
    pub(super) key: u64,
    pub(super) rtc: Rtc,
    pub(super) agent: String,
    /// Where the guest's packets come from.
    pub(super) peer: Option<SocketAddr>,
    pub(super) channel: Option<ChannelId>,
    pub(super) requests: HashMap<u32, tokio::task::AbortHandle>,
    pub(super) queue: VecDeque<Frame>,
    /// Room for the parts of answers on their way to this guest.
    pub(super) room: Arc<Semaphore>,
    pub(super) started: Instant,
    /// Since when no link of theirs opens; `None` while one does.
    pub(super) unproven: Option<Instant>,
    pub(super) alive: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        for r in self.requests.values() {
            r.abort();
        }
    }
}

impl Session {
    pub(super) fn new(key: u64, rtc: Rtc, agent: String) -> Self {
        let now = Instant::now();
        Self {
            key,
            rtc,
            agent,
            peer: None,
            channel: None,
            requests: HashMap::new(),
            queue: VecDeque::new(),
            room: Arc::new(Semaphore::new(ROOM)),
            started: now,
            unproven: Some(now),
            alive: true,
        }
    }

    /// Photos answers a guest's request well only with a link that opens, and
    /// says "gone" (410) once it is off or has expired.
    pub(super) fn judge(&mut self, status: u16) {
        match status {
            200..=299 => self.unproven = None,
            410 => {
                self.unproven.get_or_insert_with(Instant::now);
            }
            _ => {}
        }
    }

    /// Connected, but for too long without a link that opens.
    pub(super) fn outstayed(&self, now: Instant) -> bool {
        self.channel.is_some()
            && self
                .unproven
                .is_some_and(|t| now.saturating_duration_since(t) > PROVE)
    }

    /// Queues a frame; [`Self::flush`] sends what fits.
    fn write(&mut self, binary: bool, bytes: Vec<u8>, room: Option<OwnedSemaphorePermit>) {
        self.queue.push_back(Frame {
            binary,
            bytes,
            _room: room,
        });
        self.flush();
        if self.queue.len() > MAX_WAITING {
            debug!("a guest asks but reads nothing");
            self.alive = false;
        }
    }

    pub(super) fn flush(&mut self) {
        let Some(id) = self.channel else { return };
        while let Some(frame) = self.queue.front() {
            let Some(mut ch) = self.rtc.channel(id) else {
                return;
            };
            match ch.write(frame.binary, &frame.bytes) {
                Ok(true) => {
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

    pub(super) fn deliver(&mut self, up: Up) {
        let id = up.request.to_be_bytes();
        match up.what {
            What::Head(h) => {
                self.judge(h.status);
                if let Ok(json) = serde_json::to_vec(&h) {
                    self.write(false, json, None);
                }
            }
            What::Chunk(b, room) => {
                self.write(true, [&id[..], &[0], &b].concat(), Some(room));
            }
            What::End => {
                self.requests.remove(&up.request);
                self.write(true, [&id[..], &[1]].concat(), None);
            }
        }
    }
}

/// Makes room for one more guest. When every place is taken, whoever has been
/// connected longest without a link that opens goes; `false` if all have one.
pub(super) fn make_room(sessions: &mut Vec<Session>) -> bool {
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

pub(super) fn event(s: &mut Session, e: Event, target: &Arc<PathBuf>, up: &mpsc::Sender<Up>) {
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
            let back = Back {
                session: s.key,
                request: id,
                room: s.room.clone(),
                up: up.clone(),
            };
            let task = tokio::spawn(forward(target.clone(), r, s.agent.clone(), from, back));
            s.requests.insert(id, task.abort_handle());
        }
        _ => {}
    }
}

pub(super) fn refuse(s: &mut Session, request: u32, status: u16) {
    for what in [What::Head(head(request, status)), What::End] {
        let session = s.key;
        s.deliver(Up {
            session,
            request,
            what,
        });
    }
}
